use std::{
    collections::{BTreeSet, HashSet},
    fmt,
    marker::PhantomData,
    net::Ipv4Addr,
};

use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor, value::MapAccessDeserializer},
};
use sha2::{Digest, Sha256};

use super::valid_server_id;

mod v2;

use v2::V2Inventory;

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
    pub playit: bool,
}

pub(crate) enum Inventory {
    V1(V1Inventory),
    V2(V2Inventory),
}

#[derive(Default)]
pub(crate) enum SlotPool {
    #[default]
    Legacy,
    DirectV1(BTreeSet<String>),
    PlayitV2(BTreeSet<String>),
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct V1Inventory {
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

fn read_slots<'de, D: Deserializer<'de>, S: Deserialize<'de>>(
    deserializer: D,
) -> Result<Vec<S>, D::Error> {
    Vec::<Object<S>>::deserialize(deserializer)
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
        #[derive(Deserialize)]
        struct Version {
            version: u16,
        }

        let Object(Version { version }) =
            serde_json::from_str(contents).map_err(|_| ReservationError::InvalidInventory)?;
        match version {
            1 => {
                let Object(inventory): Object<V1Inventory> = serde_json::from_str(contents)
                    .map_err(|_| ReservationError::InvalidInventory)?;
                if !inventory.valid_slots() {
                    return Err(ReservationError::InvalidInventory);
                }
                Ok(Self::V1(inventory))
            }
            2 => V2Inventory::parse(contents).map(Self::V2),
            _ => Err(ReservationError::InvalidInventory),
        }
    }

    pub(crate) fn claim(
        &mut self,
        server_id: &str,
        uid: &str,
        pool: &SlotPool,
    ) -> Result<(Reservation, bool), ReservationError> {
        if let Some(assignment) = self.confirmed(server_id, uid, pool)? {
            return Ok((assignment, false));
        }
        match (self, pool) {
            (Self::V1(inventory), SlotPool::Legacy) => inventory.claim(server_id, uid, None),
            (Self::V1(inventory), SlotPool::DirectV1(slots)) => {
                inventory.claim(server_id, uid, Some(slots))
            }
            (Self::V2(inventory), SlotPool::PlayitV2(slots)) => {
                inventory.claim(server_id, uid, slots)
            }
            (Self::V2(_), SlotPool::Legacy) => Err(ReservationError::Unavailable),
            _ => Err(ReservationError::InvalidInventory),
        }
    }

    pub(crate) fn confirmed(
        &self,
        server_id: &str,
        uid: &str,
        pool: &SlotPool,
    ) -> Result<Option<Reservation>, ReservationError> {
        match (self, pool) {
            (Self::V1(inventory), SlotPool::Legacy | SlotPool::DirectV1(_)) => {
                inventory.confirmed(server_id, uid)
            }
            (Self::V2(inventory), SlotPool::Legacy) => inventory.confirmed(server_id, uid),
            (Self::V2(inventory), SlotPool::PlayitV2(_)) => {
                let assignment = inventory.confirmed(server_id, uid)?;
                if assignment.as_ref().is_some_and(|assigned| !assigned.playit) {
                    return Err(ReservationError::ResourceConflict);
                }
                Ok(assignment)
            }
            _ => Err(ReservationError::InvalidInventory),
        }
    }

    pub(crate) fn encode_update(&self) -> Result<String, ReservationError> {
        match self {
            Self::V1(inventory) => {
                serde_json::to_string(inventory).map_err(|_| ReservationError::InvalidInventory)
            }
            Self::V2(inventory) => {
                serde_json::to_string(inventory).map_err(|_| ReservationError::InvalidInventory)
            }
        }
    }
}

impl Owner {
    fn valid_unique<'a>(
        &'a self,
        legacy_port_allowed: bool,
        ids: &mut HashSet<&'a str>,
        uids: &mut HashSet<&'a str>,
    ) -> bool {
        match self {
            Self::Legacy { server_id } => {
                legacy_port_allowed && valid_server_id(server_id) && ids.insert(server_id)
            }
            Self::Registration { server_id, uid } => {
                valid_registration_owner(server_id, uid)
                    && ids.insert(server_id)
                    && uids.insert(uid)
            }
        }
    }

    fn matches_request(&self, server_id: &str, uid: &str) -> Result<bool, ReservationError> {
        match self {
            Self::Legacy { server_id: id } if id == server_id => {
                Err(ReservationError::ResourceConflict)
            }
            Self::Registration {
                server_id: id,
                uid: owner_uid,
            } if id == server_id || owner_uid == uid => {
                if id == server_id && owner_uid == uid {
                    Ok(true)
                } else {
                    Err(ReservationError::ResourceConflict)
                }
            }
            _ => Ok(false),
        }
    }
}

impl V1Inventory {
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
                && slot.owner.as_ref().is_none_or(|owner| {
                    owner.valid_unique(
                        slot.game_service_port == PUBLIC_GAME_PORT,
                        &mut owner_ids,
                        &mut owner_uids,
                    )
                })
        })
    }

    fn confirmed(
        &self,
        server_id: &str,
        uid: &str,
    ) -> Result<Option<Reservation>, ReservationError> {
        for slot in &self.slots {
            if let Some(owner) = &slot.owner
                && owner.matches_request(server_id, uid)?
            {
                return Ok(Some(slot.reservation(server_id, uid)));
            }
        }
        Ok(None)
    }

    fn claim(
        &mut self,
        server_id: &str,
        uid: &str,
        approved: Option<&BTreeSet<String>>,
    ) -> Result<(Reservation, bool), ReservationError> {
        if approved.is_some_and(|ids| {
            self.slots
                .iter()
                .filter(|slot| {
                    let ip = slot.ipv4;
                    ids.contains(&slot.id)
                        && !ip.is_unspecified()
                        && !ip.is_loopback()
                        && !ip.is_multicast()
                        && !ip.is_broadcast()
                })
                .count()
                != ids.len()
        }) {
            return Err(ReservationError::InvalidInventory);
        }
        let slot = self
            .slots
            .iter_mut()
            .filter(|slot| {
                slot.owner.is_none() && approved.is_none_or(|ids| ids.contains(&slot.id))
            })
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
        let route_revision = route_revision(&[
            "v1",
            uid,
            server_id,
            &self.id,
            &self.ipv4.to_string(),
            &self.port.to_string(),
            &self.listener_port.to_string(),
            &self.game_service_port.to_string(),
            &self.advertised_ipv4.to_string(),
        ]);
        Reservation {
            slot_id: self.id.clone(),
            ipv4: self.ipv4,
            port: self.port,
            listener_port: self.listener_port,
            game_service_port: self.game_service_port,
            advertised_ipv4: self.advertised_ipv4,
            route_revision,
            playit: false,
        }
    }
}

fn route_revision(fields: &[&str]) -> String {
    format!("sha256:{:x}", Sha256::digest(fields.join("\n").as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../tests/fixtures/reservations.json");

    const V2_FIXTURE: &str = include_str!("../../tests/fixtures/reservations-v2.json");

    #[test]
    fn reads_an_existing_v2_owner_and_the_shared_route_revision() {
        let mut inventory = Inventory::parse(V2_FIXTURE).unwrap();
        let (reservation, changed) = inventory
            .claim(
                "contract-test",
                "84c0d959-a65d-40cd-bbc1-947991ebc532",
                &SlotPool::Legacy,
            )
            .unwrap();
        assert!(!changed);
        assert_eq!(reservation.slot_id, "slot-03");
        assert_eq!(reservation.port, 35769);
        assert_eq!(reservation.game_service_port, 35769);
        assert_eq!(reservation.listener_port, 35769);
        assert_eq!(
            reservation.route_revision,
            "sha256:58996174fa49988129b2eea84abb7183d2a5d6d31a5da8612d04ed2473145c8a"
        );
        assert_eq!(
            inventory
                .claim("contract-test", "other-uid", &SlotPool::Legacy)
                .unwrap_err(),
            ReservationError::ResourceConflict
        );
        assert_eq!(
            inventory
                .claim("new-server", "new-uid", &SlotPool::Legacy)
                .unwrap_err(),
            ReservationError::Unavailable
        );
    }

    #[test]
    fn requires_the_public_game_port_through_each_playit_hop() {
        let valid: serde_json::Value = serde_json::from_str(V2_FIXTURE).unwrap();
        assert!(Inventory::parse(&valid.to_string()).is_ok());
        for field in [
            "originServicePort",
            "listenerPort",
            "gameServicePort",
            "gamePodPort",
            "advertisedPort",
        ] {
            let mut mismatch = valid.clone();
            mismatch["slots"][3][field] = serde_json::json!(35999);
            assert!(
                matches!(
                    Inventory::parse(&mismatch.to_string()),
                    Err(ReservationError::InvalidInventory)
                ),
                "accepted different Playit {field}"
            );
        }
    }

    #[test]
    fn allows_legacy_playit_origins_on_the_public_port_but_does_not_reassign_them() {
        let mut fixture: serde_json::Value = serde_json::from_str(V2_FIXTURE).unwrap();
        fixture["slots"][3]["owner"] = serde_json::json!({
            "kind": "legacy",
            "serverId": "legacy-playit"
        });
        let mut inventory = Inventory::parse(&fixture.to_string()).unwrap();
        assert_eq!(
            inventory
                .claim("legacy-playit", "new-uid", &SlotPool::Legacy)
                .unwrap_err(),
            ReservationError::ResourceConflict
        );
        fixture["slots"][0]["gameServicePort"] = serde_json::json!(35769);
        assert!(matches!(
            Inventory::parse(&fixture.to_string()),
            Err(ReservationError::InvalidInventory)
        ));
    }

    #[test]
    fn rejects_invalid_v2_port_mappings_and_duplicate_endpoints() {
        let valid: serde_json::Value = serde_json::from_str(V2_FIXTURE).unwrap();
        let invalid_values = [
            ("/slots/3/port", serde_json::json!(35769)),
            ("/slots/1/listenerPort", serde_json::json!(18777)),
            ("/slots/1/originService", serde_json::json!("factory-relay")),
            (
                "/slots/3/originService",
                serde_json::json!("test.astro-router.svc"),
            ),
            ("/slots/3/originServicePort", serde_json::json!(0)),
            ("/slots/3/gameServicePort", serde_json::json!(0)),
            ("/slots/3/gamePodPort", serde_json::json!(8777)),
            (
                "/slots/3/tunnelId",
                serde_json::json!("3b297abd-cf0a-4321-8123-000000000003"),
            ),
            (
                "/slots/3/tunnelId",
                serde_json::json!("00000000-0000-0000-0000-000000000000"),
            ),
            (
                "/slots/3/tunnelId",
                serde_json::json!("3B297ABD-CF0A-4321-8123-000000000004"),
            ),
            ("/slots/3/tunnelId", serde_json::Value::Null),
            ("/slots/3/advertisedPort", serde_json::json!(35769)),
            ("/slots/3/advertisedIpv4", serde_json::json!("192.0.2.4")),
            ("/slots/3/owner", serde_json::Value::Null),
        ];
        for (pointer, invalid) in invalid_values {
            let mut broken = valid.clone();
            let (pointer, field) = pointer.rsplit_once('/').unwrap();
            broken.pointer_mut(pointer).unwrap()[field] = invalid;
            assert!(
                matches!(
                    Inventory::parse(&broken.to_string()),
                    Err(ReservationError::InvalidInventory)
                ),
                "{pointer}/{field}"
            );
        }

        let mut duplicate = valid;
        duplicate["slots"][1]["ipv4"] = serde_json::json!("192.0.2.1");
        duplicate["slots"][1]["advertisedIpv4"] = duplicate["slots"][1]["ipv4"].clone();
        assert!(matches!(
            Inventory::parse(&duplicate.to_string()),
            Err(ReservationError::InvalidInventory)
        ));
    }

    #[test]
    fn rejects_v2_tunnel_and_ownership_contract_violations() {
        let valid: serde_json::Value = serde_json::from_str(V2_FIXTURE).unwrap();
        let shared_owner = valid["slots"][2]["owner"].clone();
        let wrong_direct = serde_json::json!({
            "id":"slot-04","ipv4":"192.0.2.3","port":35770,"listenerPort":18780,
            "gameServicePort":8777,"advertisedIpv4":"192.0.2.3","ingress":"direct",
            "originService":"slot-04-relay","originServicePort":8777,"gamePodPort":35770,
            "advertisedPort":35770
        });
        let mut malformed = [
            valid.clone(),
            valid.clone(),
            valid.clone(),
            valid.clone(),
            valid.clone(),
        ];
        malformed[0]["slots"][0]["tunnelId"] =
            serde_json::json!("3b297abd-cf0a-4321-8123-000000000001");
        malformed[1]["slots"][3]
            .as_object_mut()
            .unwrap()
            .remove("tunnelId");
        malformed[2]["slots"][3] = wrong_direct;
        malformed[3]["slots"][3]["owner"] = shared_owner.clone();
        malformed[3]["slots"][3]["owner"]["serverId"] = serde_json::json!("unique-server");
        malformed[4]["slots"][3]["owner"] = shared_owner;
        malformed[4]["slots"][3]["owner"]["uid"] = serde_json::json!("unique-uid");

        for invalid in malformed
            .map(|inventory| inventory.to_string())
            .into_iter()
            .chain([
                V2_FIXTURE.replacen(
                    "\"ingress\": \"playit\",",
                    "\"ingress\": \"playit\", \"ingress\": \"playit\",",
                    1,
                ),
                V2_FIXTURE.replacen("\"tunnelId\":", "\"unknownField\":", 1),
            ])
        {
            assert!(
                matches!(
                    Inventory::parse(&invalid),
                    Err(ReservationError::InvalidInventory)
                ),
                "accepted invalid v2 inventory {invalid}"
            );
        }
    }

    #[test]
    fn recognizes_the_shared_route_revision_without_changing_ownership() {
        let mut inventory = Inventory::parse(FIXTURE).unwrap();
        let claim = inventory.claim(
            "contract-test",
            "84c0d959-a65d-40cd-bbc1-947991ebc532",
            &SlotPool::Legacy,
        );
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
    fn direct_pool_selects_only_approved_v1_slots_and_replays_existing_owners() {
        let mut inventory = Inventory::parse(FIXTURE).unwrap();
        let approved = SlotPool::DirectV1(BTreeSet::from(["slot-04".to_owned()]));
        let excluded_free_slot = SlotPool::DirectV1(BTreeSet::from(["slot-03".to_owned()]));
        assert_eq!(
            inventory
                .claim("new-server", "uid-new", &excluded_free_slot)
                .unwrap_err(),
            ReservationError::NoIngressSlot,
        );
        let (original, changed) = inventory
            .claim(
                "contract-test",
                "84c0d959-a65d-40cd-bbc1-947991ebc532",
                &approved,
            )
            .unwrap();
        assert!(!changed);
        assert_eq!(original.game_service_port, 8778);
        let (claimed, changed) = inventory.claim("new-server", "uid-new", &approved).unwrap();
        assert!(changed);
        assert_eq!(claimed.slot_id, "slot-04");
        assert_eq!(
            inventory.claim("new-server", "uid-new", &approved).unwrap(),
            (claimed, false)
        );
        let unknown = SlotPool::DirectV1(BTreeSet::from(["slot-unknown".to_owned()]));
        assert_eq!(
            inventory
                .claim("another", "another-uid", &unknown)
                .unwrap_err(),
            ReservationError::InvalidInventory
        );
        let mut v2 = Inventory::parse(V2_FIXTURE).unwrap();
        assert_eq!(
            v2.claim("new-server", "uid-new", &approved).unwrap_err(),
            ReservationError::InvalidInventory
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
            inventory
                .claim("factory", "uid-for-factory", &SlotPool::Legacy)
                .unwrap_err(),
            ReservationError::ResourceConflict,
        );
        let (reservation, changed) = inventory
            .claim("new-server", "uid-for-new", &SlotPool::Legacy)
            .unwrap();
        assert!(changed);
        assert_eq!(reservation.slot_id, "slot-03");
        assert_eq!(
            inventory
                .claim("other-server", "uid-for-new", &SlotPool::Legacy)
                .unwrap_err(),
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
