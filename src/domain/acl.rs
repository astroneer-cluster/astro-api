use super::management::canonical_uuid;
use chrono::DateTime;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use std::{collections::HashSet, fmt, marker::PhantomData, net::Ipv4Addr};

// Serde also accepts positional arrays for named structs. Every wire object,
// including a nested entry, must be a map with its fields explicitly named.
#[derive(Serialize)]
#[serde(transparent)]
pub struct Object<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Fields<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }
        deserializer.deserialize_map(Fields(PhantomData))
    }
}

const MAX_REVISION: u64 = 9_007_199_254_740_991;
const MAX_ENTRIES: usize = 256;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Open,
    Allowlist,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Add {
    cidr: String,
    expires_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SetMode {
    mode: Mode,
}

pub enum Change {
    Add(Add),
    Remove(String),
    SetMode(SetMode),
}

pub struct Mutation {
    pub change: Change,
    binding_id: String,
    revision: u64,
}

fn normalize(cidr: &str) -> Option<String> {
    let (address, bits) = cidr.split_once('/').unwrap_or((cidr, "32"));
    let ip = address.parse::<Ipv4Addr>().ok()?;
    let prefix = bits.parse::<u32>().ok()?;
    if !(1..=32).contains(&prefix) || prefix.to_string() != bits {
        return None;
    }
    let network = Ipv4Addr::from(u32::from(ip) & (u32::MAX << (32 - prefix)));
    Some(format!("{network}/{prefix}"))
}

fn valid_expiry(expiry: &Option<String>) -> bool {
    expiry.as_deref().is_none_or(|value| {
        value.len() == 20
            && value.as_bytes()[10] == b'T'
            && value.ends_with('Z')
            && DateTime::parse_from_rfc3339(value).is_ok_and(|dt| dt.timestamp_subsec_nanos() == 0)
    })
}

impl Mutation {
    pub fn new(tag: &str, mut change: Change) -> Option<Self> {
        let (binding_id, number) = tag.strip_prefix('"')?.strip_suffix('"')?.split_once(':')?;
        let revision = number.parse::<u64>().ok()?;
        if !canonical_uuid(binding_id)
            || !(1..=MAX_REVISION).contains(&revision)
            || revision.to_string() != number
        {
            return None;
        }
        match &mut change {
            Change::Add(add) => {
                // The router checks expiry after resolving retries against durable state.
                if !valid_expiry(&add.expires_at) {
                    return None;
                }
                add.cidr = normalize(&add.cidr)?;
            }
            Change::Remove(id) if !canonical_uuid(id) => return None,
            _ => {}
        }
        Some(Self {
            change,
            binding_id: binding_id.into(),
            revision,
        })
    }
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Status {
    Applied,
    Pending,
    Failed,
    Unsupported,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    entry_id: String,
    cidr: String,
    #[serde(deserialize_with = "Option::deserialize")]
    expires_at: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    server_id: String,
    listener_port: u16,
    #[serde(deserialize_with = "Option::deserialize")]
    binding_id: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    mode: Option<Mode>,
    entries: Vec<Object<Entry>>,
    #[serde(deserialize_with = "Option::deserialize")]
    desired_revision: Option<u64>,
    #[serde(deserialize_with = "Option::deserialize")]
    applied_revision: Option<u64>,
    status: Status,
}

impl Policy {
    pub fn matches(&self, server_id: &str, mutation: Option<&Mutation>, accepted: bool) -> bool {
        if self.server_id != server_id || self.listener_port == 0 {
            return false;
        }
        if self.status == Status::Unsupported {
            return !accepted
                && mutation.is_none()
                && self.binding_id.is_none()
                && self.mode.is_none()
                && self.entries.is_empty()
                && self.desired_revision.is_none()
                && self.applied_revision.is_none();
        }
        let (Some(binding), Some(mode), Some(revision)) =
            (&self.binding_id, &self.mode, self.desired_revision)
        else {
            return false;
        };
        if !canonical_uuid(binding)
            || !(1..=MAX_REVISION).contains(&revision)
            || self.entries.len() > MAX_ENTRIES
            || self.applied_revision != (self.status == Status::Applied).then_some(revision)
            || accepted != (mutation.is_some() && self.status != Status::Applied)
        {
            return false;
        }
        let mut ids = HashSet::new();
        let mut cidrs = HashSet::new();
        if !self.entries.iter().all(|Object(entry)| {
            canonical_uuid(&entry.entry_id)
                && ids.insert(&entry.entry_id)
                && normalize(&entry.cidr).as_ref() == Some(&entry.cidr)
                && cidrs.insert(&entry.cidr)
                && valid_expiry(&entry.expires_at)
        }) {
            return false;
        }
        let Some(mutation) = mutation else {
            return true;
        };
        if binding != &mutation.binding_id {
            return false;
        }
        let advanced = revision == mutation.revision + 1;
        match &mutation.change {
            Change::Add(add) => {
                advanced
                    && self.entries.iter().any(|Object(entry)| {
                        entry.cidr == add.cidr && entry.expires_at == add.expires_at
                    })
            }
            Change::Remove(id) => advanced && !ids.contains(id),
            Change::SetMode(set) => {
                (advanced || revision == mutation.revision) && mode == &set.mode
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const BINDING: &str = "11111111-1111-4111-8111-111111111111";
    const ENTRY: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

    fn read(raw: Value) -> Policy {
        serde_json::from_value::<Object<Policy>>(raw).unwrap().0
    }

    fn policy() -> Value {
        json!({
            "server_id": "factory", "binding_id": BINDING, "listener_port": 8777,
            "mode": "allowlist", "entries": [],
            "desired_revision": 7, "applied_revision": 7, "status": "applied"
        })
    }

    #[test]
    fn only_a_mode_update_can_keep_the_previous_revision() {
        let tag = format!("\"{BINDING}:7\"");
        let mode = Mutation::new(
            &tag,
            Change::SetMode(SetMode {
                mode: Mode::Allowlist,
            }),
        )
        .unwrap();
        let remove = Mutation::new(&tag, Change::Remove(ENTRY.into())).unwrap();
        let mut raw = policy();
        let same = read(raw.clone());
        assert!(same.matches("factory", Some(&mode), false));
        assert!(!same.matches("factory", Some(&remove), false));
        raw["mode"] = json!("open");
        assert!(!read(raw.clone()).matches("factory", Some(&mode), false));
        raw["desired_revision"] = json!(8);
        raw["applied_revision"] = json!(8);
        assert!(read(raw.clone()).matches("factory", Some(&remove), false));
        raw["entries"] = json!([{"entry_id":ENTRY,"cidr":"192.0.2.1/32","expires_at":null}]);
        assert!(!read(raw).matches("factory", Some(&remove), false));
    }

    #[test]
    fn normalize_ipv4_and_limit_the_policy_size() {
        assert_eq!(normalize("203.0.113.7").as_deref(), Some("203.0.113.7/32"));
        assert_eq!(normalize("255.0.0.1/1").as_deref(), Some("128.0.0.0/1"));
        let mut raw = policy();
        raw["entries"] = json!(
            (0..256)
                .map(|i| json!({
                    "entry_id": format!("aaaaaaaa-aaaa-4aaa-8aaa-{i:012x}"),
                    "cidr": format!("192.0.2.{i}/32"),
                    "expires_at": null
                }))
                .collect::<Vec<_>>()
        );
        assert!(read(raw.clone()).matches("factory", None, false));
        raw["entries"]
            .as_array_mut()
            .unwrap()
            .push(json!({"entry_id":ENTRY,"cidr":"198.51.100.8/29","expires_at":null}));
        assert!(!read(raw).matches("factory", None, false));
    }
}
