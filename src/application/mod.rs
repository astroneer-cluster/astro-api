use std::collections::BTreeMap;

pub mod provisioning;

use crate::domain::{Caller, Permission, valid_server_id};

pub enum AccessDenied {
    UnknownServer,
    Forbidden,
}

pub fn registered_target<'a, T>(
    registry: &'a BTreeMap<String, T>,
    caller: &Caller,
    server_id: &str,
) -> Result<(&'a T, Permission), AccessDenied> {
    if !valid_server_id(server_id) {
        return Err(AccessDenied::UnknownServer);
    }
    let target = registry.get(server_id).ok_or(AccessDenied::UnknownServer)?;
    let permission = caller
        .permissions
        .get(server_id)
        .ok_or(AccessDenied::Forbidden)?;
    Ok((target, *permission))
}
