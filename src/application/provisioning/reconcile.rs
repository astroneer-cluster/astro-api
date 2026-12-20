use std::time::Instant;

use chrono::{DateTime, Utc};

use crate::domain::{
    provisioning::{ErrorCode, Registration, RegistrationIdentity, Stage, Status},
    reservations::{Reservation, ReservationError},
};

use super::Unavailable;

pub(crate) trait Backend: Send + Sync {
    fn assigned(
        &self,
        identity: &RegistrationIdentity<'_>,
        deadline: Instant,
    ) -> impl Future<Output = Result<Option<Reservation>, ReservationError>> + Send;

    fn prepare(
        &self,
        identity: &RegistrationIdentity<'_>,
        template_revision: &str,
        assignment: &Reservation,
    ) -> impl Future<Output = Result<(), ErrorCodeOrRetry>> + Send;

    fn persist(
        &self,
        identity: &RegistrationIdentity<'_>,
        status: Status,
    ) -> impl Future<Output = Result<(), Unavailable>> + Send;
}

pub(crate) enum ErrorCodeOrRetry {
    Retry,
    Failed(ErrorCode),
}

pub(crate) async fn reconcile(
    backend: &impl Backend,
    registration: &Registration,
    observed_at: DateTime<Utc>,
) -> Result<(), Unavailable> {
    let Some(identity) = registration.worker_identity() else {
        return Ok(());
    };
    let Some(status) = registration.at_stage(Stage::PrepareResources) else {
        return Ok(());
    };
    let remaining = (status.deadline - observed_at).to_std().unwrap_or_default();
    if remaining.is_zero() {
        return backend
            .persist(&identity, status.failed(ErrorCode::ProvisioningTimeout))
            .await;
    }
    let deadline = Instant::now() + remaining;
    let result = tokio::time::timeout_at(deadline.into(), async {
        let assignment = match backend.assigned(&identity, deadline).await {
            Ok(Some(assignment)) if status.matches_playit(&assignment) => assignment,
            Ok(_) | Err(ReservationError::ResourceConflict) => {
                return Err(ErrorCodeOrRetry::Failed(ErrorCode::ResourceConflict));
            }
            Err(_) => return Err(ErrorCodeOrRetry::Retry),
        };
        backend
            .prepare(&identity, &registration.spec.template_revision, &assignment)
            .await
    })
    .await;
    let next = match result {
        Ok(Ok(())) => status.prepared(),
        Ok(Err(ErrorCodeOrRetry::Failed(error))) => status.failed(error),
        Ok(Err(ErrorCodeOrRetry::Retry)) | Err(_) => return Ok(()),
    };
    backend.persist(&identity, next).await
}
