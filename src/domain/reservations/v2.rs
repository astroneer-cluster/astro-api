use std::{
    collections::{BTreeSet, HashSet},
    net::Ipv4Addr,
};

use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::domain::management::canonical_uuid;

use super::{
    Object, Owner, PUBLIC_GAME_PORT, Reservation, ReservationError, read_owner, read_slots,
    route_revision, valid_server_id,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct V2Inventory {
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
    ingress: Ingress,
    #[serde(
        default,
        deserialize_with = "read_tunnel_id",
        skip_serializing_if = "Option::is_none"
    )]
    tunnel_id: Option<String>,
    origin_service: String,
    origin_service_port: u16,
    game_pod_port: u16,
    advertised_port: u16,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Ingress {
    Direct,
    Playit,
}

impl V2Inventory {
    pub(super) fn parse(contents: &str) -> Result<Self, ReservationError> {
        let Object(inventory): Object<Self> =
            serde_json::from_str(contents).map_err(|_| ReservationError::InvalidInventory)?;
        if inventory.version != 2 || !inventory.valid_slots() {
            return Err(ReservationError::InvalidInventory);
        }
        Ok(inventory)
    }

    fn valid_slots(&self) -> bool {
        let mut ids = HashSet::new();
        let mut endpoints = HashSet::new();
        let mut listeners = HashSet::new();
        let mut origins = HashSet::new();
        let mut tunnels = HashSet::new();
        let mut owner_ids = HashSet::new();
        let mut owner_uids = HashSet::new();
        self.slots.iter().all(|slot| {
            slot.valid_mapping()
                && ids.insert(slot.id.as_str())
                && endpoints.insert((slot.ipv4, slot.port))
                && listeners.insert(slot.listener_port)
                && origins.insert((slot.origin_service.as_str(), slot.origin_service_port))
                && slot
                    .tunnel_id
                    .as_deref()
                    .is_none_or(|id| tunnels.insert(id))
                && slot.owner.as_ref().is_none_or(|owner| {
                    owner.valid_unique(
                        matches!(slot.ingress, Ingress::Playit)
                            || slot.game_service_port == PUBLIC_GAME_PORT,
                        &mut owner_ids,
                        &mut owner_uids,
                    )
                })
        })
    }

    pub(super) fn confirmed(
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

    pub(super) fn claim(
        &mut self,
        server_id: &str,
        uid: &str,
        playit_slots: &BTreeSet<String>,
    ) -> Result<(Reservation, bool), ReservationError> {
        if let Some(assignment) = self.confirmed(server_id, uid)? {
            return Ok((assignment, false));
        }
        if playit_slots.is_empty() {
            return Err(ReservationError::Unavailable);
        }
        let eligible: Vec<_> = self
            .slots
            .iter_mut()
            .filter(|slot| {
                matches!(slot.ingress, Ingress::Playit) && playit_slots.contains(&slot.id)
            })
            .collect();
        if eligible.len() != playit_slots.len() {
            return Err(ReservationError::InvalidInventory);
        }
        let slot = eligible
            .into_iter()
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
    fn valid_mapping(&self) -> bool {
        valid_server_id(&self.id)
            && !self.ipv4.is_unspecified()
            && !self.ipv4.is_multicast()
            && !self.ipv4.is_broadcast()
            && self.port != 0
            && self.listener_port != 0
            && self.game_service_port != 0
            && self.origin_service_port != 0
            && self.game_pod_port == self.port
            && self.advertised_port == self.port
            && self.advertised_ipv4 == self.ipv4
            && valid_service_name(&self.origin_service)
            && match (&self.ingress, self.tunnel_id.as_deref()) {
                (Ingress::Direct, None) => self.port == PUBLIC_GAME_PORT,
                (Ingress::Playit, Some(tunnel)) => {
                    self.origin_service_port == self.port
                        && self.listener_port == self.port
                        && self.game_service_port == self.port
                        && canonical_uuid(tunnel)
                        && Uuid::parse_str(tunnel).is_ok_and(|id| !id.is_nil())
                }
                _ => false,
            }
    }

    fn reservation(&self, server_id: &str, uid: &str) -> Reservation {
        let route_revision = route_revision(&[
            "v2",
            uid,
            server_id,
            &self.id,
            match self.ingress {
                Ingress::Direct => "direct",
                Ingress::Playit => "playit",
            },
            self.tunnel_id.as_deref().unwrap_or_default(),
            &self.origin_service,
            &self.origin_service_port.to_string(),
            &self.ipv4.to_string(),
            &self.port.to_string(),
            &self.listener_port.to_string(),
            &self.game_service_port.to_string(),
            &self.game_pod_port.to_string(),
            &self.advertised_ipv4.to_string(),
            &self.advertised_port.to_string(),
        ]);
        Reservation {
            slot_id: self.id.clone(),
            ipv4: self.ipv4,
            port: self.port,
            listener_port: self.listener_port,
            game_service_port: self.game_service_port,
            advertised_ipv4: self.advertised_ipv4,
            route_revision,
            playit: matches!(self.ingress, Ingress::Playit),
        }
    }
}

fn read_tunnel_id<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    String::deserialize(deserializer).map(Some)
}

fn valid_service_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name.as_bytes()[0].is_ascii_lowercase()
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}
