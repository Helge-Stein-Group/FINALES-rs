//! The `finales` command.
//!
//! The `db`, `server` and `devtest` groups mirror the command line of
//! FINALES2 (same names, same options). `demo` and `tenant simulate` are
//! additions for trying the system out without a lab.

use finales_cli::{demo, simulate};
use finales_core::crypto::{hex_encode, random_bytes};
use finales_core::{obj, Json, Timestamp};
use finales_server::broker::{self, ResultValidation};
use finales_server::entities::Tenant;
use finales_server::http::{self, Limits};
use finales_server::{ApiError, App, Config};
use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

const HELP: &str = "\
finales: the FINALES broker with a BPMN process engine

Usage: finales [--data-dir <dir>] <command>

Database (stop the server first; it holds the store while it runs)
  db init
  db add user <username> [--password <password>] [--usergroup <group>]...
      Without --password the password is asked for (or read from standard
      input when that is not a terminal). A password on the command line
      is visible to other local users. At least 8 characters, 10 for the
      group \"admin\"; not the username, not a common password.
  db add capability --input-filepath <file.json>
  db add tenant --input-filepath <file.json>
  db add builtin-capabilities
  db alter-state deactivate-capability --input-method-name <method>
                                       [--input-quantity <quantity>] [--yes]
  db alter-state tenant --input-uuid <uuid> --input-boolean <true|false>
  db get tenant-uuid [--input-name <name>]

Server
  server start [--ip 127.0.0.1] [--port 13371]
               [--result-validation strict|warn|off] [--ui-dir <dir>]
               [--no-fsync] [--access-log] [--token-minutes 1440]
               [--trusted-proxy] [--max-file-gib 16] [--user-quota-gib 50]
               [--max-connections 512] [--max-connections-per-address 64]
      --ip: the address to listen on; by default this computer only.
          The server speaks plain HTTP: to serve other computers, put a
          reverse proxy with TLS in front (docs/clients.md) rather than
          listening on 0.0.0.0.
      --max-file-gib: the largest file an upload in parts may grow to.
      --user-quota-gib: how much one user's files may take together
          (0: no limit; administrators are exempt).
      --max-connections-per-address: connections one other computer may
          hold at a time. Not counted for this computer itself.
      --token-minutes: how long a sign-in lasts.
      --trusted-proxy: a reverse proxy in front sets X-Forwarded-For;
          connections and failed sign-ins are then counted per address
          it reports. Only with a proxy that overwrites that header.

Archiving (stop the server first)
  export nomad --out <file.zip> [--instance <key>]... [--request <uuid>]...
               [--all] [--no-units]
      An upload for NOMAD (FAIRmat): schema, entries, workflows, raw files.
  export record --instance <key> [--out <file.json>]
      The complete record of one run: setup and log, enough to replay it.

Trying it out
  demo [--ip 127.0.0.1] [--port 13371] [--password <password>] [--delay-ms 1500]
       [--token-minutes 1440] [--trusted-proxy]
      A server with example processes, forms, people and simulated lab
      tenants. Keeps everything in memory unless --data-dir is given.
      All demo accounts share one password (made up and printed unless
      given; at least 10 characters): not for other computers to reach.
  tenant simulate --url <http://host:port> --username <administrator>
                  [--password <password>] [--with-courier] [--delay-ms 1500]
      Simulated lab tenants for a running finales-rs server. Without
      --password the password is asked for.
  devtest populate-db

The store lives in --data-dir, else in $FINALES_DATA_DIR, else in
./finales-data. Users in the group \"admin\" are administrators.
KEY_DATABASE_DUMP_ENDPOINT_ACCESS opens the database dump endpoint.
";

/// Options that are switches; every other `--option` takes a value.
const SWITCHES: [&str; 9] =
    ["yes", "no-fsync", "access-log", "with-courier", "help", "version", "all", "no-units", "trusted-proxy"];

#[derive(Debug)]
pub struct Args {
    positional: Vec<String>,
    options: BTreeMap<String, Vec<String>>,
}

impl Args {
    fn parse(raw: impl Iterator<Item = String>) -> Result<Args, String> {
        let mut args = Args { positional: Vec::new(), options: BTreeMap::new() };
        let mut raw = raw.peekable();
        while let Some(token) = raw.next() {
            let Some(option) = token.strip_prefix("--") else {
                args.positional.push(token);
                continue;
            };
            let (name, inline) = match option.split_once('=') {
                Some((name, value)) => (name, Some(value.to_string())),
                None => (option, None),
            };
            let value = if SWITCHES.contains(&name) {
                inline.unwrap_or_default()
            } else {
                match inline.or_else(|| raw.next()) {
                    Some(value) => value,
                    None => return Err(format!("--{name} needs a value")),
                }
            };
            args.options.entry(name.to_string()).or_default().push(value);
        }
        Ok(args)
    }

    pub fn value(&self, name: &str) -> Option<&str> {
        self.options.get(name).and_then(|v| v.last()).map(String::as_str)
    }

    pub fn values(&self, name: &str) -> Vec<String> {
        self.options.get(name).cloned().unwrap_or_default()
    }

    pub fn switch(&self, name: &str) -> bool {
        self.options.contains_key(name)
    }

    pub fn required(&self, name: &str) -> Result<&str, String> {
        self.value(name).ok_or_else(|| format!("--{name} is required"))
    }

    pub fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T, String> {
        match self.value(name) {
            Some(text) => text.parse().map_err(|_| format!("--{name}: {text} is not a valid number")),
            None => Ok(default),
        }
    }

    /// Refuses options the command does not know, so that a typo is not
    /// silently ignored.
    fn only(&self, known: &[&str]) -> Result<(), String> {
        match self.options.keys().find(|k| !known.contains(&k.as_str()) && k.as_str() != "data-dir") {
            Some(unknown) => Err(format!("unknown option --{unknown}")),
            None => Ok(()),
        }
    }
}

fn message(error: ApiError) -> String {
    error.message()
}

fn data_dir(args: &Args) -> PathBuf {
    args.value("data-dir")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("FINALES_DATA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("finales-data"))
}

fn open_store(args: &Args) -> Result<Arc<App>, String> {
    App::open(Config { data_dir: Some(data_dir(args)), ..Config::default() })
}

fn read_line() -> Result<String, String> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).map_err(|e| format!("cannot read the input: {e}"))?;
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Asks for a password without showing it (where the terminal allows).
pub fn prompt_password(prompt: &str, confirm: bool) -> Result<String, String> {
    if !std::io::stdin().is_terminal() {
        return read_line();
    }
    let ask = |prompt: &str| -> Result<String, String> {
        eprint!("{prompt}: ");
        let _ = std::io::stderr().flush();
        let echo = |mode: &str| std::process::Command::new("stty").arg(mode).status().is_ok_and(|s| s.success());
        let hidden = echo("-echo");
        let line = read_line();
        if hidden {
            echo("echo");
            eprintln!();
        }
        line
    };
    let password = ask(prompt)?;
    if confirm && ask("Repeat for confirmation")? != password {
        return Err("the two passwords do not match".into());
    }
    Ok(password)
}

fn read_json(path: &str) -> Result<Vec<Json>, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?;
    match Json::parse(&text).map_err(|e| format!("{path}: {e}"))? {
        Json::Arr(items) => Ok(items),
        single => Ok(vec![single]),
    }
}

fn parse_boolean(text: &str) -> Result<bool, String> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "t" | "yes" | "y" | "on" => Ok(true),
        "0" | "false" | "f" | "no" | "n" | "off" => Ok(false),
        other => Err(format!("{other} is not a boolean; use true or false")),
    }
}

fn tenant_line(tenant: &Tenant) -> String {
    format!(
        "tenant: {}, uuid: {}, is_active={}, load_time={}",
        tenant.name, tenant.uuid, tenant.is_active, tenant.load_time
    )
}

fn db_command(args: &Args, command: &[&str]) -> Result<(), String> {
    match command {
        ["init"] => {
            args.only(&[])?;
            let app = open_store(args)?;
            let dir = app.lock().data_dir().map(|d| d.display().to_string()).unwrap_or_default();
            println!("Initialized the store in {dir} with the following tables:");
            for table in [
                "users",
                "tenants",
                "capabilities",
                "requests",
                "results",
                "forms",
                "models",
                "definitions",
                "instances",
                "tasks",
                "incidents",
                "audit",
                "meta",
            ] {
                println!("   {table}");
            }
            Ok(())
        }
        ["add", "user", username] => {
            args.only(&["password", "usergroup"])?;
            let password = match args.value("password") {
                Some(password) => password.to_string(),
                None => prompt_password("Choose a password", true)?,
            };
            let app = open_store(args)?;
            let user = app.create_user(username, &password, args.values("usergroup")).map_err(message)?;
            println!(
                "Added the user {} ({}).",
                user.username,
                if user.is_admin() { "administrator" } else { "no administrator" }
            );
            Ok(())
        }
        ["add", "user"] => Err("name the user: finales db add user <username>".into()),
        ["add", "capability"] => {
            args.only(&["input-filepath"])?;
            let specs = read_json(args.required("input-filepath")?)?;
            let app = open_store(args)?;
            for spec in specs {
                let added = app.transact(|db| broker::add_capability(db, &spec, Timestamp::now())).map_err(message)?;
                println!("Added the capability {}/{} with uuid {}.", added.quantity, added.method, added.uuid);
            }
            Ok(())
        }
        ["add", "builtin-capabilities"] => {
            args.only(&[])?;
            let app = open_store(args)?;
            let added = demo::add_builtin_capabilities(&app)?;
            println!(
                "Added {added} of the {} capabilities of FINALES2_schemas; the others were present.",
                finales_schemas::capabilities().len()
            );
            Ok(())
        }
        ["add", "tenant"] => {
            args.only(&["input-filepath"])?;
            let specs = read_json(args.required("input-filepath")?)?;
            let app = open_store(args)?;
            for spec in specs {
                let added = app.transact(|db| broker::add_tenant(db, &spec, Timestamp::now())).map_err(message)?;
                println!("Added the tenant {} with uuid {}.", added.name, added.uuid);
            }
            Ok(())
        }
        ["alter-state", "deactivate-capability"] => {
            args.only(&["input-method-name", "input-quantity", "input-answer", "yes"])?;
            let method = args.required("input-method-name")?;
            let confirmed = args.switch("yes")
                || args.value("input-answer") == Some("1")
                || {
                    eprint!(
                    "This is an irreversible command for the method entry. A new entry would be needed for tenants to register to the method. Enter 1 if you wish to proceed: "
                );
                    read_line()?.trim() == "1"
                };
            if !confirmed {
                println!("Nothing was changed.");
                return Ok(());
            }
            let app = open_store(args)?;
            let changed = app
                .transact(|db| broker::deactivate_capability(db, args.value("input-quantity"), method))
                .map_err(message)?;
            println!("Deactivated the capability {}/{}.", changed.quantity, changed.method);
            Ok(())
        }
        ["alter-state", "tenant"] => {
            args.only(&["input-uuid", "input-boolean"])?;
            let uuid = args.required("input-uuid")?;
            let active = parse_boolean(args.required("input-boolean")?)?;
            let app = open_store(args)?;
            app.transact(|db| broker::alter_tenant_state(db, uuid, active)).map_err(message)?;
            println!("The tenant {uuid} now has is_active={active}.");
            Ok(())
        }
        ["get", "tenant-uuid"] => {
            args.only(&["input-name"])?;
            let app = open_store(args)?;
            let db = app.lock();
            let name = args.value("input-name").filter(|n| !n.is_empty());
            let mut found: Vec<&Tenant> = db.tenants.iter().filter(|t| name.is_none_or(|n| t.name == n)).collect();
            found.sort_by(|a, b| a.load_time.cmp(&b.load_time));
            match (found.is_empty(), name) {
                (true, Some(name)) => Err(format!("No tenant exists with the provided name ({name})")),
                (true, None) => Err("No tenants in the database".into()),
                _ => {
                    for tenant in found {
                        println!("{}", tenant_line(tenant));
                    }
                    Ok(())
                }
            }
        }
        _ => Err("unknown db command; see finales --help".into()),
    }
}

pub fn server_config(args: &Args, data_dir: Option<PathBuf>) -> Result<Config, String> {
    let result_validation = match args.value("result-validation") {
        Some(text) => ResultValidation::parse(text)
            .ok_or_else(|| format!("--result-validation: use strict, warn or off, not {text}"))?,
        None => ResultValidation::Strict,
    };
    let token_minutes = args.number::<i64>("token-minutes", Config::default().token_minutes)?;
    if !(1..=525_600).contains(&token_minutes) {
        return Err(format!("--token-minutes: use 1 to 525600 (a year), not {token_minutes}"));
    }
    Ok(Config {
        data_dir,
        result_validation,
        fsync: !args.switch("no-fsync"),
        ui_dir: args.value("ui-dir").map(PathBuf::from),
        dump_key: std::env::var("KEY_DATABASE_DUMP_ENDPOINT_ACCESS").ok().filter(|k| !k.is_empty()),
        access_log: args.switch("access-log"),
        max_file_bytes: args.number::<u64>("max-file-gib", 16)?.max(1).saturating_mul(1 << 30),
        user_quota_bytes: args.number::<u64>("user-quota-gib", 50)?.saturating_mul(1 << 30),
        token_minutes,
        trusted_proxy: args.switch("trusted-proxy"),
        ..Config::default()
    })
}

/// What the HTTP server allows, from the options of `server start` and
/// `demo`.
pub fn server_limits(args: &Args) -> Result<Limits, String> {
    let defaults = Limits::default();
    let max_connections = args.number::<usize>("max-connections", defaults.max_connections)?;
    if max_connections <= defaults.reserved_connections {
        return Err(format!("--max-connections: use more than {}", defaults.reserved_connections));
    }
    Ok(Limits {
        max_connections,
        max_connections_per_peer: args
            .number::<usize>("max-connections-per-address", defaults.max_connections_per_peer)?
            .max(1),
        // Behind a proxy that is trusted, clients are told apart by the
        // address it names; without one, a proxy on this computer must
        // not make all its users share one allowance.
        trust_forwarded_for: args.switch("trusted-proxy"),
        loopback_exempt: true,
        ..defaults
    })
}

/// The options `server start` and `demo` share (see [`server_config`]).
const SERVER_OPTIONS: [&str; 12] = [
    "ip",
    "port",
    "result-validation",
    "ui-dir",
    "no-fsync",
    "access-log",
    "max-file-gib",
    "token-minutes",
    "trusted-proxy",
    "user-quota-gib",
    "max-connections",
    "max-connections-per-address",
];

/// Where the server listens unless told otherwise: on this computer only.
/// (FINALES2 listens on every interface; over plain HTTP that hands
/// passwords and tokens to the network.)
pub const DEFAULT_IP: &str = "127.0.0.1";

/// The address to listen on: `--ip`, else [`DEFAULT_IP`].
pub fn listen_ip(args: &Args) -> &str {
    args.value("ip").unwrap_or(DEFAULT_IP)
}

pub fn bind(ip: &str, port: u16) -> Result<TcpListener, String> {
    TcpListener::bind((ip, port)).map_err(|e| format!("cannot listen on {ip}:{port}: {e}"))
}

/// The address to print for a listener: the one it really listens on.
pub fn shown_address(listener: &TcpListener) -> String {
    match listener.local_addr() {
        Ok(address) => shown(&address),
        Err(_) => "http://localhost".to_string(),
    }
}

fn shown(address: &SocketAddr) -> String {
    if address.ip().is_unspecified() {
        format!("http://{address} (every network interface of this computer)")
    } else {
        format!("http://{address}")
    }
}

/// What to tell the operator when other computers can reach the server.
fn exposure_warning(address: &SocketAddr) -> Option<String> {
    if address.ip().is_loopback() {
        return None;
    }
    Some(format!(
        "Warning: listening on {address}, which other computers can reach, over plain HTTP.\n\
         Warning: passwords and sign-in tokens travel unencrypted unless a TLS proxy is in front (docs/clients.md)."
    ))
}

fn warn_if_exposed(listener: &TcpListener) -> bool {
    match listener.local_addr().ok().as_ref().and_then(exposure_warning) {
        Some(warning) => {
            eprintln!("{warning}");
            true
        }
        None => false,
    }
}

fn server_start(args: &Args) -> Result<(), String> {
    args.only(&SERVER_OPTIONS)?;
    let app = App::open(server_config(args, Some(data_dir(args)))?)?;
    {
        let db = app.lock();
        if db.users.is_empty() {
            eprintln!("There are no users yet. Stop the server and run: finales db add user <name> --usergroup admin");
        }
    }
    let listener = bind(listen_ip(args), args.number("port", 13371)?)?;
    warn_if_exposed(&listener);
    app.spawn_timer_thread();
    println!("finales-rs is serving {} (data in {})", shown_address(&listener), data_dir(args).display());
    http::serve(listener, app, server_limits(args)?).map_err(|e| format!("the server stopped: {e}"))
}

/// Dummy data for development, after `finales devtest populate-db`.
fn devtest_populate(args: &Args) -> Result<(), String> {
    args.only(&[])?;
    let app = open_store(args)?;
    let now = Timestamp::now();
    let summary = app
        .transact(|db| {
            let capability = obj! {
                "quantity" => "DummyQuantity",
                "method" => "DummyMethod",
                "json_schema_specifications" => obj! {
                    "type" => "object",
                    "properties" => obj! {
                        "temperature" => obj! { "type" => "number", "description" => "the temperature of the system (this is just a temporary stand in)" },
                    },
                    "required" => vec!["temperature"],
                },
                "json_schema_result_output" => obj! { "type" => "object" },
            };
            if broker::find_capability(db, "DummyQuantity", "DummyMethod").is_none() {
                broker::add_capability(db, &capability, now)?;
            }
            let suffix = hex_encode(&random_bytes(3));
            let tenant = broker::add_tenant(
                db,
                &obj! {
                    "name" => format!("DummyTenant-{suffix}"),
                    "limitations" => vec![obj! {
                        "quantity" => "DummyQuantity",
                        "method" => "DummyMethod",
                        "limitations" => vec![obj! { "temperature" => vec![obj! { "min" => 5, "max" => 20 }] }],
                    }],
                    "contact_person" => "Dummy contact",
                },
                now,
            )?;
            let parameters = obj! { "DummyMethod" => obj! { "temperature" => 42 } };
            let request = broker::create_request(
                db,
                broker::NewRequest {
                    quantity: "DummyQuantity".into(),
                    methods: vec!["DummyMethod".into()],
                    parameters: parameters.clone(),
                    tenant_uuid: tenant.uuid.clone(),
                    terms: Default::default(),
                },
                false,
                None,
                None,
                now,
            )?;
            let result = broker::create_result(
                db,
                broker::NewResult {
                    data: obj! { "temperature" => 42, "comment" => "dummy result" },
                    quantity: "DummyQuantity".into(),
                    method: vec!["DummyMethod".into()],
                    parameters,
                    tenant_uuid: tenant.uuid.clone(),
                    request_uuid: request.clone(),
                },
                false,
                None,
                ResultValidation::Strict,
                now,
            )?;
            Ok((tenant, request, result))
        })
        .map_err(message)?;
    println!("Added the capability DummyQuantity/DummyMethod (if it was missing),");
    println!("the tenant {} ({}),", summary.0.name, summary.0.uuid);
    println!("the request {} and its result {}.", summary.1, summary.2);
    Ok(())
}

fn export_nomad(args: &Args) -> Result<(), String> {
    args.only(&["out", "instance", "request", "all", "no-units"])?;
    let out = args.required("out")?;
    let scope = finales_server::nomad::Scope {
        instances: args.values("instance"),
        requests: args.values("request"),
        all: args.switch("all"),
        units: !args.switch("no-units"),
        viewer: None,
    };
    let app = open_store(args)?;
    let mut db = app.lock();
    // Elements are named by what the models call them.
    let keys: Vec<String> = db.definitions.iter().map(|d| d.key.clone()).collect();
    for key in keys {
        let _ = finales_server::process::model_of(&mut db, &key);
    }
    let bytes = finales_server::nomad::export(&db, &app.blobs, &scope, Timestamp::now())?;
    std::fs::write(out, &bytes).map_err(|e| format!("cannot write {out}: {e}"))?;
    println!(
        "Wrote {out} ({} kB). Upload it to NOMAD as one file; the README inside says how.",
        bytes.len() / 1024 + 1
    );
    Ok(())
}

fn export_record(args: &Args) -> Result<(), String> {
    args.only(&["out", "instance"])?;
    let key = args.required("instance")?;
    let app = open_store(args)?;
    let record = finales_server::record::instance_record(&app.lock(), key, None)
        .ok_or_else(|| format!("there is no process instance {key}"))?;
    match args.value("out") {
        Some(out) => std::fs::write(out, record.to_pretty()).map_err(|e| format!("cannot write {out}: {e}")),
        None => {
            println!("{}", record.to_pretty());
            Ok(())
        }
    }
}

fn tenant_simulate(args: &Args) -> Result<(), String> {
    args.only(&["url", "username", "password", "with-courier", "delay-ms"])?;
    let url = args.required("url")?;
    let username = args.required("username")?;
    let password = match args.value("password") {
        Some(password) => password.to_string(),
        None => prompt_password("Password", false)?,
    };
    let administrator = finales_tenant::Client::new(url, username, &password).map_err(|e| e.to_string())?;
    let options =
        finales_tenant::sim::SimOptions { delay: std::time::Duration::from_millis(args.number("delay-ms", 1500)?) };
    let running = simulate::start(url, &administrator, args.switch("with-courier"), options, false)?;
    println!("Simulated tenants serving {url}: {}.", running.names.join(", "));
    println!("Their results are made up by simple models; they are not measurements. Press Ctrl+C to stop.");
    for handle in running.handles {
        let _ = handle.join();
    }
    Ok(())
}

fn run_demo(args: &Args) -> Result<(), String> {
    let mut known = SERVER_OPTIONS.to_vec();
    known.extend(["password", "delay-ms", "with-courier"]);
    args.only(&known)?;
    // In memory unless a data directory was asked for explicitly.
    let persistent = args.value("data-dir").map(PathBuf::from);
    let app = App::open(server_config(args, persistent.clone())?)?;
    let fresh = app.lock().users.is_empty();
    let password = match args.value("password") {
        Some(password) => password.to_string(),
        None => hex_encode(&random_bytes(6)),
    };
    let listener = bind(listen_ip(args), args.number("port", 13371)?)?;
    if warn_if_exposed(&listener) {
        eprintln!(
            "Warning: all demo accounts, the administrator included, share one password, printed below. Do not put real data here."
        );
    }
    let address = shown_address(&listener);
    let url = format!("http://{}", listener.local_addr().map_err(|e| e.to_string())?);
    app.spawn_timer_thread();
    let handler = app.clone();
    let limits = server_limits(args)?;
    let server = std::thread::spawn(move || http::serve(listener, handler, limits));

    if fresh {
        eprintln!("Setting up the demo (accounts, capabilities, simulated tenants, example processes) ...");
        let options = demo::DemoOptions {
            password: password.clone(),
            delay: std::time::Duration::from_millis(args.number("delay-ms", 1500)?),
            with_courier: args.switch("with-courier"),
            quiet: true,
        };
        let running = demo::set_up(&app, &url, &options)?;
        demo::start_work(&url, &password)?;
        println!("finales-rs demo is serving {address}");
        println!();
        println!("  Sign in as   admin   administrator");
        println!("               ada     researcher (groups research, modeler): places orders, reviews results, deploys processes");
        println!("               lena    lab staff (group lab): carries samples");
        println!("               omar    purchasing (group purchasing): approves large orders");
        println!("  Password     {password}   (the same for all four)");
        println!();
        println!("  Simulated tenants: {}.", running.names.join(", "));
        println!("  Their results come from simple made-up models; they are not measurements.");
        match &persistent {
            Some(dir) => println!("  Data is kept in {}.", dir.display()),
            None => println!("  Everything is kept in memory and is gone when you stop the demo (Ctrl+C)."),
        }
    } else {
        println!("finales-rs is serving {address} with the data found in the data directory.");
        println!("The demo was set up there before; sign in with the accounts created then.");
        println!("Simulated tenants are not started again; run `finales tenant simulate` for them.");
    }
    server.join().map_err(|_| "the server thread failed".to_string())?.map_err(|e| format!("the server stopped: {e}"))
}

fn run(args: &Args) -> Result<(), String> {
    let command: Vec<&str> = args.positional.iter().map(String::as_str).collect();
    if args.switch("version") {
        println!("finales-rs {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    match command.as_slice() {
        [] | ["help"] => {
            print!("{HELP}");
            Ok(())
        }
        _ if args.switch("help") => {
            print!("{HELP}");
            Ok(())
        }
        ["db", rest @ ..] => db_command(args, rest),
        ["server", "start"] => server_start(args),
        ["devtest", "populate-db"] => devtest_populate(args),
        ["tenant", "simulate"] => tenant_simulate(args),
        ["export", "nomad"] => export_nomad(args),
        ["export", "record"] => export_record(args),
        ["demo"] => run_demo(args),
        other => Err(format!("unknown command: {}; see finales --help", other.join(" "))),
    }
}

fn main() -> ExitCode {
    let outcome = Args::parse(std::env::args().skip(1)).and_then(|args| run(&args));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("finales: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Args, String> {
        Args::parse(line.split_whitespace().map(str::to_string))
    }

    #[test]
    fn arguments() {
        let args =
            parse("db add user ada --usergroup admin --usergroup lab --password=s3cret-pw --data-dir /tmp/x").unwrap();
        assert_eq!(args.positional, ["db", "add", "user", "ada"]);
        assert_eq!(args.values("usergroup"), ["admin", "lab"]);
        assert_eq!(args.value("password"), Some("s3cret-pw"));
        assert_eq!(data_dir(&args), PathBuf::from("/tmp/x"));
        assert!(args.only(&["password", "usergroup"]).is_ok());
        assert_eq!(args.only(&["password"]).unwrap_err(), "unknown option --usergroup");

        let args = parse("server start --no-fsync --port 8080 --access-log").unwrap();
        assert!(args.switch("no-fsync") && args.switch("access-log") && !args.switch("yes"));
        assert_eq!(args.number("port", 13371u16).unwrap(), 8080);
        assert_eq!(args.number("delay-ms", 1500u64).unwrap(), 1500);
        assert!(parse("server start --port").unwrap_err().contains("needs a value"));
        assert!(parse("server start --port x").unwrap().number("port", 1u16).is_err());
    }

    #[test]
    fn the_server_listens_on_this_computer_only_unless_told_otherwise() {
        assert_eq!(listen_ip(&parse("server start").unwrap()), "127.0.0.1");
        assert_eq!(listen_ip(&parse("demo --port 1").unwrap()), "127.0.0.1");
        assert_eq!(listen_ip(&parse("server start --ip 0.0.0.0").unwrap()), "0.0.0.0");

        let address = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(exposure_warning(&address("127.0.0.1:13371")), None);
        assert_eq!(exposure_warning(&address("[::1]:13371")), None);
        for open in ["0.0.0.0:13371", "192.168.1.20:13371", "[::]:13371"] {
            let warning = exposure_warning(&address(open)).expect("a warning");
            assert_eq!(warning.lines().count(), 2, "{warning}");
            assert!(warning.contains(open) && warning.contains("unencrypted") && warning.contains("TLS proxy"));
        }
        // The address printed is the real one, not "localhost".
        assert_eq!(shown(&address("127.0.0.1:13371")), "http://127.0.0.1:13371");
        assert!(shown(&address("0.0.0.0:13371")).starts_with("http://0.0.0.0:13371 "));
        let listener = bind(listen_ip(&parse("server start").unwrap()), 0).unwrap();
        assert!(listener.local_addr().unwrap().ip().is_loopback());
        assert!(!warn_if_exposed(&listener));
    }

    #[test]
    fn sessions_and_proxy_options() {
        let config = |line: &str| server_config(&parse(line).unwrap(), None);
        let default = config("server start").unwrap();
        assert_eq!((default.token_minutes, default.trusted_proxy), (1440, false));
        let set = config("server start --token-minutes 30 --trusted-proxy").unwrap();
        assert_eq!((set.token_minutes, set.trusted_proxy), (30, true));
        assert!(config("demo --token-minutes 0").unwrap_err().contains("--token-minutes"));
        assert!(config("demo --token-minutes soon").is_err());
        // Both commands know the options.
        assert!(parse("server start --token-minutes 30 --trusted-proxy").unwrap().only(&SERVER_OPTIONS).is_ok());
    }

    #[test]
    fn booleans_as_click_reads_them() {
        for yes in ["1", "true", "True", "yes", "on"] {
            assert_eq!(parse_boolean(yes), Ok(true));
        }
        for no in ["0", "false", "No", "off"] {
            assert_eq!(parse_boolean(no), Ok(false));
        }
        assert!(parse_boolean("maybe").is_err());
    }
}
