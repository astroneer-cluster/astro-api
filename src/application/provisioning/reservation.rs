use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};

use crate::domain::{
    provisioning::{ErrorCode, Registration, ReservationPhase, ReservationWork, Status},
    reservations::{Reservation, ReservationError},
};

use super::Unavailable;

const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) trait Backend: Send + Sync {
    fn reserve(
        &self,
        work: &ReservationWork<'_>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Reservation, ReservationError>> + Send;

    fn confirm(
        &self,
        work: &ReservationWork<'_>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Option<Reservation>, ReservationError>> + Send;

    fn persist(
        &self,
        work: &ReservationWork<'_>,
        status: Status,
    ) -> impl Future<Output = Result<(), Unavailable>> + Send;
}

pub(crate) async fn reconcile(
    backend: &impl Backend,
    registration: &Registration,
    observed_at: DateTime<Utc>,
) -> Result<(), Unavailable> {
    let Some(work) = registration.reservation_work() else {
        return Ok(());
    };
    let (deadline, repair) = match work.phase {
        ReservationPhase::Initialize => {
            let deadline = observed_at
                .checked_add_signed(TimeDelta::minutes(15))
                .ok_or(Unavailable)?;
            return backend.persist(&work, Status::reserving(deadline)).await;
        }
        ReservationPhase::ReserveUntil(deadline) => (deadline, false),
        ReservationPhase::ConfirmLateAssignment(deadline) => (deadline, true),
    };
    let remaining = (deadline - observed_at).to_std().unwrap_or_default();
    if repair || remaining.is_zero() {
        let observation = backend
            .confirm(&work, Instant::now() + ATTEMPT_TIMEOUT)
            .await;
        let status = match observation {
            Ok(None) if repair => return Ok(()),
            Ok(assignment) => {
                Status::reservation_failed(deadline, ErrorCode::ProvisioningTimeout, assignment)
            }
            Err(ReservationError::ResourceConflict) if !repair => {
                Status::reservation_failed(deadline, ErrorCode::ResourceConflict, None)
            }
            Err(_) => return Ok(()),
        };
        return backend.persist(&work, status).await;
    }
    let attempt_deadline = Instant::now() + remaining.min(ATTEMPT_TIMEOUT);
    let status = match backend.reserve(&work, attempt_deadline).await {
        Ok(assignment) => Status::reserved(deadline, assignment),
        Err(ReservationError::NoIngressSlot) => {
            Status::reservation_failed(deadline, ErrorCode::NoIngressSlot, None)
        }
        Err(ReservationError::ResourceConflict) => {
            Status::reservation_failed(deadline, ErrorCode::ResourceConflict, None)
        }
        Err(_) => return Ok(()),
    };
    backend.persist(&work, status).await
}

#[cfg(test)]
mod tests;
