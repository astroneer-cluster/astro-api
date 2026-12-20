use sha2::{Digest, Sha256};

use crate::domain::{
    Caller, Permission,
    provisioning::{Operation, Registration},
};

pub struct Unavailable;

pub enum CreateError {
    Conflict,
    Unconfirmed,
    Unavailable,
    Paused,
}

#[derive(Debug)]
pub enum IntakeError {
    Conflict,
    NotFound,
    Unavailable,
}

pub enum LifecycleError {
    Forbidden,
    Pending,
}

pub fn lifecycle_access(
    grant: Permission,
    required: Permission,
    registration: &Registration,
) -> Result<(), LifecycleError> {
    if matches!((grant, required), (Permission::View, Permission::Operate)) {
        return Err(LifecycleError::Forbidden);
    }
    if !registration.succeeded() {
        return Err(LifecycleError::Pending);
    }
    Ok(())
}

pub trait Registry: Send + Sync {
    fn create(
        &self,
        requested: Registration,
    ) -> impl Future<Output = Result<Registration, CreateError>> + Send;
    fn get(
        &self,
        server: &str,
    ) -> impl Future<Output = Result<Option<Registration>, Unavailable>> + Send;
}

pub async fn submit(
    registry: &impl Registry,
    caller: &Caller,
    server: &str,
    key: &str,
    revision: &str,
) -> Result<Operation, IntakeError> {
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    let requested = Registration::requested(server, &caller.id, digest, revision);
    let spec = requested.spec.clone();
    let persisted = match registry.create(requested).await {
        Ok(registration) if registration.spec == spec => registration,
        Ok(_) | Err(CreateError::Unavailable) => return Err(IntakeError::Unavailable),
        Err(CreateError::Conflict | CreateError::Unconfirmed | CreateError::Paused) => {
            let registered = read(registry, server)
                .await?
                .ok_or(IntakeError::Unavailable)?;
            if registered.spec.creator != caller.id
                || registered.spec.idempotency_key_digest != spec.idempotency_key_digest
            {
                return Err(IntakeError::Conflict);
            }
            registered
        }
    };
    if !persisted.valid_for(server) {
        return Err(IntakeError::Unavailable);
    }
    Ok(persisted.operation())
}

pub async fn lookup(
    registry: &impl Registry,
    caller: &Caller,
    server: &str,
    id: &str,
) -> Result<Operation, IntakeError> {
    if !caller.can_create && !caller.permissions.contains_key(server) {
        return Err(IntakeError::NotFound);
    }
    let record = read(registry, server).await?.ok_or(IntakeError::NotFound)?;
    if record.spec.operation_id != id
        || !(caller.permissions.contains_key(server)
            || (caller.can_create && record.spec.creator == caller.id))
    {
        return Err(IntakeError::NotFound);
    }
    Ok(record.operation())
}

pub async fn read(
    registry: &impl Registry,
    server: &str,
) -> Result<Option<Registration>, IntakeError> {
    let record = registry
        .get(server)
        .await
        .map_err(|_| IntakeError::Unavailable)?;
    if record.as_ref().is_some_and(|r| !r.valid_for(server)) {
        return Err(IntakeError::Unavailable);
    }
    Ok(record)
}

#[cfg(test)]
mod tests;

pub(crate) mod reconcile;
pub(crate) mod reservation;
