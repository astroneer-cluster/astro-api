use std::{collections::HashSet, fmt, marker::PhantomData, net::Ipv4Addr};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use sha2::{Digest, Sha256};

use super::valid_server_id;

const PUBLIC_GAME_PORT: u16 = 8777;

#[derive(Debug, PartialEq, Eq)]
pub enum ReservationError {
    InvalidRegistration,
    InvalidInventory,
    ResourceConflict,
    NoIngressSlot,
    Unavailable,
    DeadlineExceeded,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Reservation {
    pub slot_id: String,
    pub ipv4: Ipv4Addr,
    pub port: u16,
    pub listener_port: u16,
    pub game_service_port: u16,
    pub advertised_ipv4: Ipv4Addr,
    pub route_revision: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    version: u16,
    #[serde(deserialize_with = "read_slots")]
    slots: Vec<Slot>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Slot {
    id: String,
    ipv4: Ipv4Addr,
    port: u16,
    listener_port: u16,
    game_service_port: u16,
    advertised_ipv4: Ipv4Addr,
    #[serde(
        default,
        deserialize_with = "read_owner",
        skip_serializing_if = "Option::is_none"
    )]
    owner: Option<Owner>,
}

#[derive(Deserialize, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Owner {
    Legacy { server_id: String },
    Registration { server_id: String, uid: String },
}

// Restrict the encoding to maps while keeping Serde's field validation on the original entries.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

fn read_slots<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<Slot>, D::Error> {
    Vec::<Object<Slot>>::deserialize(deserializer)
        .map(|slots| slots.into_iter().map(|Object(slot)| slot).collect())
}

fn read_owner<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Owner>, D::Error> {
    Object::<Owner>::deserialize(deserializer).map(|Object(owner)| Some(owner))
}

pub(crate) fn valid_registration_owner(server_id: &str, uid: &str) -> bool {
    valid_server_id(server_id) && valid_uid(uid)
}

fn valid_uid(uid: &str) -> bool {
    !uid.is_empty() && !uid.contains(['\r', '\n'])
}

impl Inventory {
    pub(crate) fn parse(contents: &str) -> Result<Self, ReservationError> {
        let Object(inventory): Object<Self> =
            serde_json::from_str(contents).map_err(|_| ReservationError::InvalidInventory)?;
        if inventory.version != 1 || !inventory.valid_slots() {
            return Err(ReservationError::InvalidInventory);
        }
        Ok(inventory)
    }

    fn valid_slots(&self) -> bool {
        let mut ids = HashSet::new();
        let mut addresses = HashSet::new();
        let mut listeners = HashSet::new();
        let mut owner_ids = HashSet::new();
        let mut owner_uids = HashSet::new();
        self.slots.iter().all(|slot| {
            valid_server_id(&slot.id)
                && ids.insert(slot.id.as_str())
                && addresses.insert(slot.ipv4)
                && slot.port == PUBLIC_GAME_PORT
                && slot.listener_port != 0
                && listeners.insert(slot.listener_port)
                && slot.game_service_port != 0
                && slot.advertised_ipv4 == slot.ipv4
                && match &slot.owner {
                    Some(Owner::Legacy { server_id }) => {
                        slot.game_service_port == PUBLIC_GAME_PORT
                            && valid_server_id(server_id)
                            && owner_ids.insert(server_id)
                    }
                    Some(Owner::Registration { server_id, uid }) => {
                        valid_registration_owner(server_id, uid)
                            && owner_ids.insert(server_id)
                            && owner_uids.insert(uid)
                    }
                    None => true,
                }
        })
    }

    pub(crate) fn claim(
        &mut self,
        server_id: &str,
        uid: &str,
    ) -> Result<(Reservation, bool), ReservationError> {
        for slot in &self.slots {
            match &slot.owner {
                Some(Owner::Legacy {
                    server_id: owner_id,
                }) if owner_id == server_id => {
                    return Err(ReservationError::ResourceConflict);
                }
                Some(Owner::Registration {
                    server_id: owner_id,
                    uid: owner_uid,
                }) if owner_id == server_id || owner_uid == uid => {
                    if owner_id != server_id || owner_uid != uid {
                        return Err(ReservationError::ResourceConflict);
                    }
                    return Ok((slot.reservation(server_id, uid), false));
                }
                _ => {}
            }
        }
        let slot = self
            .slots
            .iter_mut()
            .filter(|slot| slot.owner.is_none())
            .min_by(|left, right| left.id.cmp(&right.id))
            .ok_or(ReservationError::NoIngressSlot)?;
        slot.owner = Some(Owner::Registration {
            server_id: server_id.to_owned(),
            uid: uid.to_owned(),
        });
        Ok((slot.reservation(server_id, uid), true))
    }
}

impl Slot {
    fn reservation(&self, server_id: &str, uid: &str) -> Reservation {
        let revision_input = [
            "v1",
            uid,
            server_id,
            &self.id,
            &self.ipv4.to_string(),
            &self.port.to_string(),
            &self.listener_port.to_string(),
            &self.game_service_port.to_string(),
            &self.advertised_ipv4.to_string(),
        ]
        .join("\n");
        Reservation {
            slot_id: self.id.clone(),
            ipv4: self.ipv4,
            port: self.port,
            listener_port: self.listener_port,
            game_service_port: self.game_service_port,
            advertised_ipv4: self.advertised_ipv4,
            route_revision: format!("sha256:{:x}", Sha256::digest(revision_input.as_bytes())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/reservations.json");

    #[test]
    fn recognizes_the_shared_route_revision_without_changing_ownership() {
        let mut inventory = Inventory::parse(FIXTURE).unwrap();
        let claim = inventory.claim("contract-test", "84c0d959-a65d-40cd-bbc1-947991ebc532");
        let (reservation, changed) = claim.unwrap();
        assert!(!changed);
        assert_eq!(reservation.slot_id, "slot-03");
        assert_eq!(reservation.game_service_port, 8778);
        assert_eq!(
            reservation.route_revision,
            "sha256:4f869d4f472e11047c633097472045c06dc51379a006ed8e6d6c83abffbf7171"
        );
    }

    #[test]
    fn chooses_the_lowest_free_slot_and_does_not_take_legacy_ownership() {
        let mut fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        let slots = fixture["slots"].as_array_mut().unwrap();
        slots[2].as_object_mut().unwrap().remove("owner");
        slots.reverse();
        let mut inventory = Inventory::parse(&fixture.to_string()).unwrap();
        assert_eq!(
            inventory.claim("factory", "uid-for-factory").unwrap_err(),
            ReservationError::ResourceConflict,
        );
        let (reservation, changed) = inventory.claim("new-server", "uid-for-new").unwrap();
        assert!(changed);
        assert_eq!(reservation.slot_id, "slot-03");
        assert_eq!(
            inventory.claim("other-server", "uid-for-new").unwrap_err(),
            ReservationError::ResourceConflict,
        );
    }

    #[test]
    fn rejects_malformed_inventory_without_interpreting_slots_as_free() {
        let fixture: serde_json::Value = serde_json::from_str(FIXTURE).unwrap();
        let invalid_values = [
            ("/version", serde_json::json!(2)),
            ("/slots/0/listenerPort", serde_json::json!(18778)),
            ("/slots/0/gameServicePort", serde_json::json!(0)),
            ("/slots/0/gameServicePort", serde_json::json!(8778)),
            ("/slots/0/ipv4", serde_json::json!("192.000.2.1")),
            ("/slots/0/advertisedIpv4", serde_json::json!("192.0.2.8")),
            ("/slots/0/owner", serde_json::Value::Null),
            ("/slots/2/owner/serverId", serde_json::json!("second")),
            ("/slots/2/owner/uid", serde_json::json!("broken\nuid")),
        ];
        for (pointer, invalid) in invalid_values {
            let mut broken = fixture.clone();
            *broken.pointer_mut(pointer).unwrap() = invalid;
            assert!(
                matches!(
                    Inventory::parse(&broken.to_string()),
                    Err(ReservationError::InvalidInventory)
                ),
                "{pointer}"
            );
        }
    }

    #[test]
    fn requires_objects_for_inventory_slots_and_owners() {
        let malformed = [
            ("inventory", r#"[1,[]]"#),
            (
                "slot",
                r#"{"version":1,"slots":[["slot-a","192.0.2.9",8777,18779,8777,"192.0.2.9"]]}"#,
            ),
            (
                "owner",
                r#"{"version":1,"slots":[{"id":"slot-a","ipv4":"192.0.2.9","port":8777,"listenerPort":18779,"gameServicePort":8777,"advertisedIpv4":"192.0.2.9","owner":["legacy","world"]}]}"#,
            ),
        ];
        let accepted: Vec<_> = malformed
            .iter()
            .filter_map(|(level, inventory)| Inventory::parse(inventory).is_ok().then_some(level))
            .collect();
        assert!(
            accepted.is_empty(),
            "accepted non-object values at {accepted:?}"
        );
    }

    #[test]
    fn still_rejects_duplicate_unknown_and_missing_object_fields() {
        let slot = FIXTURE.replacen(
            r#""id": "slot-01","#,
            r#""id": "slot-01", "id": "slot-01","#,
            1,
        );
        let duplicate_kind = FIXTURE.replacen(
            r#""kind": "legacy","#,
            r#""kind": "legacy", "kind": "legacy","#,
            1,
        );
        let duplicate_owner_id = FIXTURE.replacen(
            r#""serverId": "factory""#,
            r#""serverId": "factory", "serverId": "factory""#,
            1,
        );
        let malformed = [
            r#"{"version":1,"version":1,"slots":[]}"#.to_owned(),
            r#"{"version":1,"slots":[],"unexpected":true}"#.to_owned(),
            r#"{"version":1}"#.to_owned(),
            slot,
            FIXTURE.replacen(
                r#""port": 8777,"#,
                r#""unexpected": true, "port": 8777,"#,
                1,
            ),
            FIXTURE.replacen(r#""port": 8777,"#, "", 1),
            duplicate_kind,
            duplicate_owner_id,
            FIXTURE.replacen(
                r#""serverId": "factory""#,
                r#""serverId": "factory", "unexpected": true"#,
                1,
            ),
            FIXTURE.replacen(r#", "serverId": "factory""#, "", 1),
        ];
        for (index, inventory) in malformed.iter().enumerate() {
            assert!(
                matches!(
                    Inventory::parse(inventory),
                    Err(ReservationError::InvalidInventory)
                ),
                "accepted malformed object fixture {index}",
            );
        }
    }
}
