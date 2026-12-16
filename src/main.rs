use std::{
    collections::HashSet,
    error::Error,
    fmt, fs,
    net::{IpAddr, Ipv4Addr},
    path::Path,
    process::{self, Command},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

mod config;
mod monitor;
#[cfg(test)]
mod tests;

use config::Config;
use monitor::{SERVER_LOADS, ServerLoad, start_server_monitor};

const DEFAULT_CONFIG_PATH: &str = "configuration/config.yaml";
const OVS_BRIDGE: &str = "br0";
const VLAN_ID_MIN: i64 = 100;
const VLAN_ID_MAX: i64 = 4094;
const USER_SUBNET_PREFIX: u8 = 20;

#[derive(Clone)]
struct AppState {
    ssh_connect_timeout_seconds: u64,
    database: Arc<Mutex<Connection>>,
}

#[derive(Deserialize)]
struct CreateContainerRequest {
    user_id: String,
    name: String,
    image: String,
}

#[derive(Serialize)]
struct ServerStatus {
    ip: IpAddr,
    container_count: Option<usize>,
    error: Option<String>,
}

#[derive(Serialize)]
struct CreateContainerResponse {
    container_id: String,
    name: String,
    image: String,
    server: IpAddr,
    vlan_id: u16,
    ip_address: Ipv4Addr,
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

struct CreatedContainer {
    server: IpAddr,
    container_id: String,
    vlan_id: u16,
    ip_address: Ipv4Addr,
}

#[derive(Debug)]
enum ContainerCreateError {
    BadRequest(String),
    Database(String),
    Remote(String),
    Unavailable(String),
}

impl ContainerCreateError {
    fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Remote(_) => StatusCode::BAD_GATEWAY,
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl fmt::Display for ContainerCreateError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(message)
            | Self::Database(message)
            | Self::Remote(message)
            | Self::Unavailable(message) => formatter.write_str(message),
        }
    }
}

impl Error for ContainerCreateError {}

fn main() {
    if let Err(error) = run_server() {
        eprintln!("error: {error}");
        process::exit(1);
    }
}

fn run_server() -> Result<(), Box<dyn Error>> {
    let config_path = std::env::var("TOGETHER_WE_CLOUD_CONFIG")
        .unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_owned());
    let config_contents = fs::read_to_string(config_path)?;
    let config: Config = serde_yaml::from_str(&config_contents)?;
    config.validate()?;
    let database = open_database(&config.database_path)?;

    let first_scan = start_server_monitor(
        config.servers.clone(),
        config.monitor_interval_minutes,
        config.ssh_connect_timeout_seconds,
    )?;
    first_scan.recv()?;

    let app = Router::new()
        .route("/health", get(health))
        .route("/servers", get(server_status))
        .route("/containers", post(create_container_handler))
        .with_state(AppState {
            ssh_connect_timeout_seconds: config.ssh_connect_timeout_seconds,
            database: Arc::new(Mutex::new(database)),
        });

    let address = format!("{}:{}", config.host, config.port);
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(&address).await?;
        println!("TogetherWeCloud REST API listening on http://{address}");
        axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_signal())
            .await
            .map_err(|error| -> Box<dyn Error> { error.into() })
    })?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({ "status": "ok" }))
}

async fn server_status(State(_state): State<AppState>) -> Json<Vec<ServerStatus>> {
    let loads = SERVER_LOADS
        .get()
        .expect("server monitor initializes the global load data")
        .read()
        .map(|loads| {
            loads
                .iter()
                .map(|load| ServerStatus {
                    ip: load.ip,
                    container_count: load.container_count.clone().ok(),
                    error: load.container_count.clone().err(),
                })
                .collect()
        })
        .unwrap_or_default();
    Json(loads)
}

async fn create_container_handler(
    State(state): State<AppState>,
    Json(request): Json<CreateContainerRequest>,
) -> Result<(StatusCode, Json<CreateContainerResponse>), (StatusCode, Json<ErrorResponse>)> {
    if request.user_id.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: "user_id must not be empty".to_owned(),
            }),
        ));
    }

    let created = match state.database.lock() {
        Ok(mut database) => create_container(
            &mut database,
            &request.user_id,
            &request.name,
            &request.image,
            state.ssh_connect_timeout_seconds,
        ),
        Err(_) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: "database lock was poisoned".to_owned(),
                }),
            ));
        }
    };

    match created {
        Ok(created) => Ok((
            StatusCode::CREATED,
            Json(CreateContainerResponse {
                container_id: created.container_id,
                name: request.name,
                image: request.image,
                server: created.server,
                vlan_id: created.vlan_id,
                ip_address: created.ip_address,
            }),
        )),
        Err(error) => Err((
            error.status_code(),
            Json(ErrorResponse {
                error: error.to_string(),
            }),
        )),
    }
}

fn create_container(
    database: &mut Connection,
    user_id: &str,
    name: &str,
    image: &str,
    ssh_connect_timeout_seconds: u64,
) -> Result<CreatedContainer, ContainerCreateError> {
    validate_container_name(name)
        .map_err(|error| ContainerCreateError::BadRequest(error.to_string()))?;
    if user_id.trim().is_empty() {
        return Err(ContainerCreateError::BadRequest(
            "user_id must not be empty".to_owned(),
        ));
    }
    if image.is_empty() || image.starts_with('-') {
        return Err(ContainerCreateError::BadRequest(
            "image must be non-empty and must not start with '-'".to_owned(),
        ));
    }

    let server_ip = {
        let loads = SERVER_LOADS
            .get()
            .expect("server monitor initializes the global load data")
            .read()
            .map_err(|_| {
                ContainerCreateError::Unavailable("server load data was poisoned".to_owned())
            })?;
        let selected = select_server(&loads);
        if selected.is_ok() {
            for load in loads.iter() {
                if let Err(error) = &load.container_count {
                    eprintln!("warning: skipping server {}: {error}", load.ip);
                }
            }
        }
        selected.map_err(ContainerCreateError::Unavailable)?
    };

    let transaction = database
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| ContainerCreateError::Database(error.to_string()))?;
    let vlan_id = get_or_allocate_user_vlan(&transaction, user_id)
        .map_err(|error| ContainerCreateError::Database(error.to_string()))?;
    let ip_address = allocate_container_ip(&transaction, vlan_id)
        .map_err(|error| ContainerCreateError::Database(error.to_string()))?;
    let container_id = create_ovs_container(
        server_ip,
        name,
        image,
        vlan_id,
        ip_address,
        ssh_connect_timeout_seconds,
    )
    .map_err(|error| ContainerCreateError::Remote(error.to_string()))?;

    let save_result = store_container_id(&transaction, user_id, &container_id).and_then(|()| {
        store_container_network(&transaction, &container_id, user_id, vlan_id, ip_address)
    });
    if let Err(error) = save_result {
        let cleanup_error =
            cleanup_remote_container(server_ip, &container_id, ssh_connect_timeout_seconds)
                .err()
                .map(|error| format!("; cleanup failed: {error}"))
                .unwrap_or_default();
        return Err(ContainerCreateError::Database(format!(
            "container {container_id} was created, but its database record could not be saved: {error}{cleanup_error}"
        )));
    }

    if let Err(error) = transaction.commit() {
        let cleanup_error =
            cleanup_remote_container(server_ip, &container_id, ssh_connect_timeout_seconds)
                .err()
                .map(|error| format!("; cleanup failed: {error}"))
                .unwrap_or_default();
        return Err(ContainerCreateError::Database(format!(
            "container {container_id} was created, but its database transaction could not be committed: {error}{cleanup_error}"
        )));
    }

    if let Err(error) = increment_container_count(server_ip) {
        eprintln!("warning: container was created, but its load count was not updated: {error}");
    }
    Ok(CreatedContainer {
        server: server_ip,
        container_id,
        vlan_id,
        ip_address,
    })
}

fn open_database(path: &str) -> Result<Connection, Box<dyn Error>> {
    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let database = Connection::open(path)?;
    initialize_database(&database)?;
    Ok(database)
}

fn initialize_database(database: &Connection) -> Result<(), rusqlite::Error> {
    database.execute_batch(
        "PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS user_containers (
            container_id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_user_containers_user_id
            ON user_containers(user_id);
        CREATE TABLE IF NOT EXISTS user_vlans (
            user_id TEXT PRIMARY KEY,
            vlan_id INTEGER NOT NULL UNIQUE CHECK (vlan_id BETWEEN 100 AND 4094)
        );
        CREATE TABLE IF NOT EXISTS container_networks (
            container_id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            vlan_id INTEGER NOT NULL,
            ip_address TEXT NOT NULL UNIQUE,
            FOREIGN KEY (container_id) REFERENCES user_containers(container_id),
            FOREIGN KEY (user_id) REFERENCES user_vlans(user_id)
        );
        CREATE INDEX IF NOT EXISTS idx_container_networks_vlan
            ON container_networks(vlan_id);",
    )
}

fn store_container_id(
    database: &Connection,
    user_id: &str,
    container_id: &str,
) -> Result<(), rusqlite::Error> {
    database.execute(
        "INSERT INTO user_containers (container_id, user_id) VALUES (?1, ?2)",
        params![container_id, user_id],
    )?;
    Ok(())
}

fn store_container_network(
    database: &Connection,
    container_id: &str,
    user_id: &str,
    vlan_id: u16,
    ip_address: Ipv4Addr,
) -> Result<(), rusqlite::Error> {
    database.execute(
        "INSERT INTO container_networks (container_id, user_id, vlan_id, ip_address)
         VALUES (?1, ?2, ?3, ?4)",
        params![container_id, user_id, vlan_id, ip_address.to_string()],
    )?;
    Ok(())
}

fn get_or_allocate_user_vlan(
    transaction: &Transaction<'_>,
    user_id: &str,
) -> Result<u16, Box<dyn Error>> {
    if let Some(vlan_id) = transaction
        .query_row(
            "SELECT vlan_id FROM user_vlans WHERE user_id = ?1",
            [user_id],
            |row| row.get::<_, u16>(0),
        )
        .optional()?
    {
        return Ok(vlan_id);
    }

    let existing_vlans = {
        let mut statement = transaction.prepare(
            "SELECT vlan_id FROM user_vlans WHERE vlan_id BETWEEN ?1 AND ?2 ORDER BY vlan_id",
        )?;
        statement
            .query_map(params![VLAN_ID_MIN, VLAN_ID_MAX], |row| {
                row.get::<_, i64>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?
    };
    let mut next_vlan = VLAN_ID_MIN;
    for existing_vlan in existing_vlans {
        if existing_vlan == next_vlan {
            next_vlan += 1;
        } else if existing_vlan > next_vlan {
            break;
        }
    }
    if next_vlan > VLAN_ID_MAX {
        return Err("no VLAN IDs are available in the configured range 100-4094".into());
    }

    transaction.execute(
        "INSERT INTO user_vlans (user_id, vlan_id) VALUES (?1, ?2)",
        params![user_id, next_vlan],
    )?;
    Ok(next_vlan as u16)
}

fn allocate_container_ip(
    transaction: &Transaction<'_>,
    vlan_id: u16,
) -> Result<Ipv4Addr, Box<dyn Error>> {
    let network = subnet_for_vlan(vlan_id)?;
    let network_number = u32::from(network);
    let used_addresses = {
        let mut statement =
            transaction.prepare("SELECT ip_address FROM container_networks WHERE vlan_id = ?1")?;
        statement
            .query_map([vlan_id], |row| row.get::<_, String>(0))?
            .map(|address| {
                address?.parse::<Ipv4Addr>().map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .collect::<Result<HashSet<_>, _>>()?
    };

    for host_offset in 1..((1 << (32 - USER_SUBNET_PREFIX)) - 1) {
        let address = Ipv4Addr::from(network_number + host_offset);
        if !used_addresses.contains(&address) {
            return Ok(address);
        }
    }
    Err(format!("no container IP addresses remain in VLAN {vlan_id} subnet").into())
}

fn subnet_for_vlan(vlan_id: u16) -> Result<Ipv4Addr, Box<dyn Error>> {
    if !(VLAN_ID_MIN as u16..=VLAN_ID_MAX as u16).contains(&vlan_id) {
        return Err(format!("VLAN ID {vlan_id} is outside 100-4094").into());
    }
    let subnet_index = u32::from(vlan_id) - VLAN_ID_MIN as u32;
    let second_octet = (subnet_index / 16) as u8;
    let third_octet = ((subnet_index % 16) * 16) as u8;
    Ok(Ipv4Addr::new(10, second_octet, third_octet, 0))
}

fn create_ovs_container(
    server: IpAddr,
    name: &str,
    image: &str,
    vlan_id: u16,
    ip_address: Ipv4Addr,
    ssh_connect_timeout_seconds: u64,
) -> Result<String, Box<dyn Error>> {
    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "ovs-vsctl".to_owned(),
            "br-exists".to_owned(),
            OVS_BRIDGE.to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;

    let output = run_remote_command(
        server,
        &[
            "docker".to_owned(),
            "run".to_owned(),
            "-d".to_owned(),
            "--network=none".to_owned(),
            "--name".to_owned(),
            name.to_owned(),
            image.to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    let container_id = match parse_container_id(&output.stdout) {
        Ok(container_id) => container_id,
        Err(error) => {
            let cleanup = run_remote_command(
                server,
                &[
                    "docker".to_owned(),
                    "rm".to_owned(),
                    "-f".to_owned(),
                    name.to_owned(),
                ],
                ssh_connect_timeout_seconds,
            )
            .map(|_| ());
            return Err(with_cleanup_error(
                format!("Docker created {name} but returned an invalid container ID: {error}"),
                cleanup,
            )
            .into());
        }
    };

    let (host_interface, container_interface) = container_veth_names(&container_id)?;
    if let Err(error) = attach_container_to_ovs(
        server,
        &container_id,
        &host_interface,
        &container_interface,
        vlan_id,
        ip_address,
        ssh_connect_timeout_seconds,
    ) {
        return Err(with_cleanup_error(
            format!("failed to attach container {container_id} to VLAN {vlan_id}: {error}"),
            cleanup_remote_container(server, &container_id, ssh_connect_timeout_seconds),
        )
        .into());
    }

    Ok(container_id)
}

fn attach_container_to_ovs(
    server: IpAddr,
    container_id: &str,
    host_interface: &str,
    container_interface: &str,
    vlan_id: u16,
    ip_address: Ipv4Addr,
    ssh_connect_timeout_seconds: u64,
) -> Result<(), Box<dyn Error>> {
    let inspect_output = run_remote_command(
        server,
        &[
            "docker".to_owned(),
            "inspect".to_owned(),
            "--format={{.State.Pid}}".to_owned(),
            container_id.to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    let container_pid = String::from_utf8(inspect_output.stdout)?
        .trim()
        .parse::<u32>()?;
    if container_pid == 0 {
        return Err(format!("container {container_id} has no running process").into());
    }

    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "ip".to_owned(),
            "link".to_owned(),
            "add".to_owned(),
            host_interface.to_owned(),
            "type".to_owned(),
            "veth".to_owned(),
            "peer".to_owned(),
            "name".to_owned(),
            container_interface.to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;

    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "ovs-vsctl".to_owned(),
            "add-port".to_owned(),
            OVS_BRIDGE.to_owned(),
            host_interface.to_owned(),
            "--".to_owned(),
            "set".to_owned(),
            "Port".to_owned(),
            host_interface.to_owned(),
            format!("tag={vlan_id}"),
            "--".to_owned(),
            "set".to_owned(),
            "Interface".to_owned(),
            host_interface.to_owned(),
            format!("external_ids:container_id={container_id}"),
            "external_ids:container_iface=eth0".to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;

    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "ip".to_owned(),
            "link".to_owned(),
            "set".to_owned(),
            host_interface.to_owned(),
            "up".to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "ip".to_owned(),
            "link".to_owned(),
            "set".to_owned(),
            container_interface.to_owned(),
            "netns".to_owned(),
            container_pid.to_string(),
        ],
        ssh_connect_timeout_seconds,
    )?;

    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "nsenter".to_owned(),
            "--target".to_owned(),
            container_pid.to_string(),
            "--net".to_owned(),
            "ip".to_owned(),
            "link".to_owned(),
            "set".to_owned(),
            "dev".to_owned(),
            container_interface.to_owned(),
            "name".to_owned(),
            "eth0".to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "nsenter".to_owned(),
            "--target".to_owned(),
            container_pid.to_string(),
            "--net".to_owned(),
            "ip".to_owned(),
            "addr".to_owned(),
            "add".to_owned(),
            format!("{ip_address}/{USER_SUBNET_PREFIX}"),
            "dev".to_owned(),
            "eth0".to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    run_remote_command(
        server,
        &[
            "sudo".to_owned(),
            "-n".to_owned(),
            "nsenter".to_owned(),
            "--target".to_owned(),
            container_pid.to_string(),
            "--net".to_owned(),
            "ip".to_owned(),
            "link".to_owned(),
            "set".to_owned(),
            "eth0".to_owned(),
            "up".to_owned(),
        ],
        ssh_connect_timeout_seconds,
    )?;
    Ok(())
}

fn container_veth_names(container_id: &str) -> Result<(String, String), Box<dyn Error>> {
    if container_id.len() < 12 || !container_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("invalid container ID for generating network interface names".into());
    }
    let suffix = &container_id[..container_id.len().min(14)];
    Ok((format!("h{suffix}"), format!("c{suffix}")))
}

fn cleanup_remote_container(
    server: IpAddr,
    container_id: &str,
    ssh_connect_timeout_seconds: u64,
) -> Result<(), Box<dyn Error>> {
    let (host_interface, _) = container_veth_names(container_id)?;
    let cleanup_script = format!(
        "set -e; \
         sudo -n ovs-vsctl --if-exists del-port {} {}; \
         docker rm -f {}; \
         if sudo -n ip link show dev {} >/dev/null 2>&1; then \
             sudo -n ip link delete dev {}; \
         fi",
        shell_quote(OVS_BRIDGE),
        shell_quote(&host_interface),
        shell_quote(container_id),
        shell_quote(&host_interface),
        shell_quote(&host_interface),
    );
    run_remote_command(
        server,
        &["sh".to_owned(), "-c".to_owned(), cleanup_script],
        ssh_connect_timeout_seconds,
    )?;
    Ok(())
}

fn with_cleanup_error(message: String, cleanup_result: Result<(), Box<dyn Error>>) -> String {
    match cleanup_result {
        Ok(()) => message,
        Err(error) => format!("{message}; cleanup failed: {error}"),
    }
}

fn run_remote_command(
    ip: IpAddr,
    arguments: &[String],
    ssh_connect_timeout_seconds: u64,
) -> Result<std::process::Output, Box<dyn Error>> {
    let remote_command = arguments
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o"])
        .arg(format!("ConnectTimeout={ssh_connect_timeout_seconds}"))
        .arg("--")
        .arg(ssh_target(ip))
        .arg(remote_command)
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(format!(
            "SSH command failed with status {}{}",
            output.status,
            if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            }
        )
        .into());
    }
    Ok(output)
}

fn parse_container_id(stdout: &[u8]) -> Result<String, Box<dyn Error>> {
    let container_id = std::str::from_utf8(stdout)?.trim();
    if !(12..=64).contains(&container_id.len())
        || !container_id.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Docker did not return a valid container ID".into());
    }
    Ok(container_id.to_owned())
}

fn increment_container_count(ip: IpAddr) -> Result<(), Box<dyn Error>> {
    let mut loads = SERVER_LOADS
        .get()
        .expect("server monitor initializes the global load data")
        .write()
        .map_err(|_| "server load data was poisoned")?;
    let load = loads
        .iter_mut()
        .find(|load| load.ip == ip)
        .ok_or("selected server is missing from the load data")?;
    let count = load
        .container_count
        .as_mut()
        .map_err(|error| format!("cannot update container count for {ip}: {error}"))?;
    *count = count.checked_add(1).ok_or("container count overflow")?;
    Ok(())
}

fn select_server(loads: &[ServerLoad]) -> Result<IpAddr, String> {
    loads
        .iter()
        .filter_map(|load| {
            load.container_count
                .as_ref()
                .ok()
                .map(|count| (load.ip, count))
        })
        .min_by_key(|(_, count)| *count)
        .map(|(ip, _)| ip)
        .ok_or_else(|| {
            let failures = loads
                .iter()
                .filter_map(|load| {
                    load.container_count
                        .as_ref()
                        .err()
                        .map(|error| format!("{}: {error}", load.ip))
                })
                .collect::<Vec<_>>()
                .join("; ");
            format!("no servers could be reached via SSH ({failures})")
        })
}

fn ssh_target(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    }
}

fn validate_container_name(name: &str) -> Result<(), Box<dyn Error>> {
    let valid = !name.is_empty()
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'));
    if !valid {
        return Err("container name must start with a letter or digit and contain only letters, digits, '.', '_' or '-'".into());
    }
    Ok(())
}

fn shell_quote(argument: &str) -> String {
    format!("'{}'", argument.replace('\'', "'\\''"))
}
