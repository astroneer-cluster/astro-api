use std::time::{Duration, Instant};

use chrono::{DateTime, TimeDelta, Utc};

use crate::domain::{
    provisioning::{ErrorCode, Registration, ReservationWork, Status},
    reservations::{Reservation, ReservationError},
};

use super::Unavailable;

pub(crate) trait Backend: Send + Sync {
    fn reserve(
        &self,
        work: &ReservationWork<'_>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Reservation, ReservationError>> + Send;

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
    let Some(deadline) = work.deadline else {
        let deadline = observed_at
            .checked_add_signed(TimeDelta::minutes(15))
            .ok_or(Unavailable)?;
        return backend.persist(&work, Status::reserving(deadline)).await;
    };
    let Some(remaining) = (deadline - observed_at)
        .to_std()
        .ok()
        .filter(|time| !time.is_zero())
    else {
        return backend
            .persist(
                &work,
                Status::reservation_failed(deadline, ErrorCode::ProvisioningTimeout),
            )
            .await;
    };
    let attempt_deadline = Instant::now() + remaining.min(Duration::from_secs(3));
    let status = match backend.reserve(&work, attempt_deadline).await {
        Ok(assignment) => Status::reserved(deadline, assignment),
        Err(ReservationError::NoIngressSlot) => {
            Status::reservation_failed(deadline, ErrorCode::NoIngressSlot)
        }
        Err(ReservationError::ResourceConflict) => {
            Status::reservation_failed(deadline, ErrorCode::ResourceConflict)
        }
        Err(_) => return Ok(()),
    };
    backend.persist(&work, status).await
}

#[cfg(test)]
mod tests;
