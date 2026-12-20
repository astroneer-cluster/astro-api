use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use reqwest::{Method, StatusCode, header};
use serde_json::Value;

use super::{internal::read_json, kubernetes::KubernetesClient};
use crate::domain::reservations::{
    Inventory, Reservation, ReservationError, valid_registration_owner,
};

const PATH: &str = "/api/v1/namespaces/astro-servers/configmaps/astro-route-reservations";
const INVENTORY_KEY: &str = "reservations.json";
const MAX_CONFIG_MAP_RESPONSE: usize = 2 * 1024 * 1024;

/// Client for the precreated endpoint reservation inventory.
pub struct Reservations {
    kubernetes: KubernetesClient,
    playit_slots: BTreeSet<String>,
}

impl Reservations {
    pub fn in_cluster() -> Result<Self, &'static str> {
        Ok(Self {
            kubernetes: KubernetesClient::in_cluster()?,
            playit_slots: BTreeSet::new(),
        })
    }

    pub(super) fn with_playit_slots(mut self, slots: impl IntoIterator<Item = String>) -> Self {
        self.playit_slots = slots.into_iter().collect();
        self
    }

    /// Confirm the slot for a verified registration before updating its status.
    pub async fn reserve(
        &self,
        server_id: &str,
        uid: &str,
        deadline: Instant,
    ) -> Result<Reservation, ReservationError> {
        validate_request(server_id, uid, deadline)?;
        tokio::time::timeout_at(
            deadline.into(),
            self.reserve_before_deadline(server_id, uid),
        )
        .await
        .map_err(|_| ReservationError::DeadlineExceeded)?
    }

    pub(super) async fn confirm(
        &self,
        server_id: &str,
        uid: &str,
        deadline: Instant,
    ) -> Result<Option<Reservation>, ReservationError> {
        validate_request(server_id, uid, deadline)?;
        tokio::time::timeout_at(deadline.into(), async {
            let document = self.read().await?;
            parse_inventory(&document)?.confirmed(server_id, uid)
        })
        .await
        .map_err(|_| ReservationError::DeadlineExceeded)?
    }

    async fn reserve_before_deadline(
        &self,
        server_id: &str,
        uid: &str,
    ) -> Result<Reservation, ReservationError> {
        let mut retry_delay = Duration::from_millis(25);
        loop {
            let mut document = self.read().await?;
            let mut inventory = parse_inventory(&document)?;
            let (reservation, requires_update) =
                inventory.claim(server_id, uid, &self.playit_slots)?;
            if !requires_update {
                return Ok(reservation);
            }
            document["data"][INVENTORY_KEY] = Value::String(inventory.encode_update()?);
            self.update(&document).await?;
            tokio::time::sleep(retry_delay).await;
            retry_delay = (retry_delay * 2).min(Duration::from_secs(1));
        }
    }

    async fn read(&self) -> Result<Value, ReservationError> {
        let response = self
            .kubernetes
            .request(Method::GET, PATH)
            .await
            .map_err(|_| ReservationError::Unavailable)?
            .send()
            .await
            .map_err(|_| ReservationError::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(ReservationError::Unavailable);
        }
        let document: Value = read_json(response, MAX_CONFIG_MAP_RESPONSE)
            .await
            .ok_or(ReservationError::InvalidInventory)?;
        if document["apiVersion"] != "v1"
            || document["kind"] != "ConfigMap"
            || document["metadata"]["name"] != "astro-route-reservations"
            || document["metadata"]["namespace"] != "astro-servers"
            || document["metadata"]["resourceVersion"]
                .as_str()
                .is_none_or(str::is_empty)
        {
            return Err(ReservationError::InvalidInventory);
        }
        Ok(document)
    }

    async fn update(&self, document: &Value) -> Result<(), ReservationError> {
        let body = serde_json::to_vec(document).map_err(|_| ReservationError::InvalidInventory)?;
        let response = self
            .kubernetes
            .request(Method::PUT, PATH)
            .await
            .map_err(|_| ReservationError::Unavailable)?
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await;
        match response {
            Ok(response)
                if !response.status().is_success()
                    && !response.status().is_server_error()
                    && !matches!(
                        response.status(),
                        StatusCode::CONFLICT
                            | StatusCode::TOO_MANY_REQUESTS
                            | StatusCode::REQUEST_TIMEOUT
                    ) =>
            {
                Err(ReservationError::Unavailable)
            }
            // A conflict, successful write, or unconfirmed response is followed by a fresh read.
            _ => Ok(()),
        }
    }
}

fn validate_request(server_id: &str, uid: &str, deadline: Instant) -> Result<(), ReservationError> {
    if !valid_registration_owner(server_id, uid) {
        return Err(ReservationError::InvalidRegistration);
    }
    if Instant::now() >= deadline {
        return Err(ReservationError::DeadlineExceeded);
    }
    Ok(())
}

fn parse_inventory(document: &Value) -> Result<Inventory, ReservationError> {
    document["data"][INVENTORY_KEY]
        .as_str()
        .ok_or(ReservationError::InvalidInventory)
        .and_then(Inventory::parse)
}

#[cfg(test)]
mod tests;
