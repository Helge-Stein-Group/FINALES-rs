//! Starting the simulated lab tenants against a running server.
//!
//! Each simulated tenant gets its own account and its own registration,
//! and then talks to the server over HTTP exactly as a real tenant would.

use finales_core::crypto::{hex_encode, random_bytes};
use finales_core::obj;
use finales_tenant::sim::{self, SimOptions};
use finales_tenant::{Client, ClientError};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

pub struct Simulators {
    pub names: Vec<String>,
    pub stops: Vec<Arc<AtomicBool>>,
    pub handles: Vec<JoinHandle<()>>,
}

/// Creates the account `name` with a fresh password, or gives an existing
/// account a fresh one.
fn service_account(administrator: &Client, name: &str) -> Result<String, ClientError> {
    let password = hex_encode(&random_bytes(18));
    let created = administrator.post(
        "/api/v1/users",
        &obj! { "username" => name, "password" => password, "usergroups" => vec!["simulators"] },
    );
    match created {
        Ok(_) => Ok(password),
        Err(ClientError::Http { status: 400, .. }) => {
            administrator
                .patch(&format!("/api/v1/users/{name}"), &obj! { "password" => password, "active" => true })?;
            Ok(password)
        }
        Err(other) => Err(other),
    }
}

/// Registers the simulated tenants (where they are not registered yet) and
/// starts one thread for each.
pub fn start(
    url: &str,
    administrator: &Client,
    with_courier: bool,
    options: SimOptions,
    quiet: bool,
) -> Result<Simulators, String> {
    let mut running = Simulators { names: Vec::new(), stops: Vec::new(), handles: Vec::new() };
    // The catalyst campaign and the calendar use capabilities that are not
    // in FINALES2_schemas: register those the server does not have yet.
    let known = administrator.get("/api/v1/capabilities", &[]).map_err(|e| format!("capabilities: {e}"))?;
    for capability in finales_tenant::lab::capabilities() {
        let (quantity, method) = (capability.str_at("quantity"), capability.str_at("method"));
        let present = known
            .as_array()
            .into_iter()
            .flatten()
            .any(|c| c.str_at("quantity") == quantity && c.str_at("method") == method);
        if !present {
            administrator
                .post("/api/v1/capabilities", &capability)
                .map_err(|e| format!("{}/{}: {e}", quantity.unwrap_or_default(), method.unwrap_or_default()))?;
        }
    }
    for (name, make) in sim::catalogue() {
        if name == "Courier simulator" && !with_courier {
            continue;
        }
        let describe = |e: ClientError| format!("{name}: {e}");
        let account = sim::account_of(name);
        let password = service_account(administrator, &account).map_err(describe)?;
        let client = Client::new(url, &account, &password).map_err(describe)?;
        let mut tenant = make(client, options);
        tenant.sleep = Duration::from_millis(400);
        // The server says when there is something to do.
        tenant.wake = true;
        if quiet {
            tenant.log = Box::new(|_| {});
        }
        match tenant.find_registration().map_err(describe)? {
            Some(uuid) => {
                // Registered by an earlier run: make sure the (new) account
                // may act for it.
                administrator
                    .patch(&format!("/api/v1/tenants/{uuid}"), &obj! { "members" => vec![account.as_str()] })
                    .map_err(describe)?;
            }
            None => {
                tenant.register_with(administrator).map_err(describe)?;
            }
        }
        running.names.push(name.to_string());
        running.stops.push(tenant.stop.clone());
        let handle = std::thread::Builder::new()
            .name(account)
            .spawn(move || tenant.run())
            .map_err(|e| format!("cannot start a thread for {name}: {e}"))?;
        running.handles.push(handle);
    }
    Ok(running)
}
