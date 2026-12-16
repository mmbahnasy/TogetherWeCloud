use std::{
    error::Error,
    fs,
    net::IpAddr,
    process::{self, Command},
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    routing::{get, post},
};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

mod config;
mod monitor;
#[cfg(test)]
mod tests;

use config::Config;
use monitor::{SERVER_LOADS, ServerLoad, start_server_monitor};

const DEFAULT_CONFIG_PATH: &str = "configuration/config.yaml";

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
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
}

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

    match create_container(
        &request.name,
        &request.image,
        state.ssh_connect_timeout_seconds,
    ) {
        Ok((server, container_id)) => {
            let save_result = state
                .database
                .lock()
                .map_err(|_| "database lock was poisoned".to_owned())
                .and_then(|database| {
                    store_container_id(&database, &request.user_id, &container_id)
                        .map_err(|error| error.to_string())
                });
            if let Err(error) = save_result {
                return Err((
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!(
                            "container {container_id} was created, but its user mapping could not be saved: {error}"
                        ),
                    }),
                ));
            }

            Ok((
                StatusCode::CREATED,
                Json(CreateContainerResponse {
                    container_id,
                    name: request.name,
                    image: request.image,
                    server,
                }),
            ))
        }
        Err(error) => Err((
            StatusCode::BAD_REQUEST,
            Json(ErrorResponse {
                error: error.to_string(),
            }),
        )),
    }
}

fn create_container(
    name: &str,
    image: &str,
    ssh_connect_timeout_seconds: u64,
) -> Result<(IpAddr, String), Box<dyn Error>> {
    validate_container_name(name)?;
    if image.is_empty() || image.starts_with('-') {
        return Err("image must be non-empty and must not start with '-'".into());
    }

    let server_ip = {
        let loads = SERVER_LOADS
            .get()
            .expect("server monitor initializes the global load data")
            .read()
            .map_err(|_| "server load data was poisoned")?;
        let selected = select_server(&loads);
        if selected.is_ok() {
            for load in loads.iter() {
                if let Err(error) = &load.container_count {
                    eprintln!("warning: skipping server {}: {error}", load.ip);
                }
            }
        }
        selected?
    };

    let remote_args = [
        "docker".to_owned(),
        "run".to_owned(),
        "-d".to_owned(),
        "--name".to_owned(),
        name.to_owned(),
        image.to_owned(),
    ];
    let remote_command = remote_args
        .iter()
        .map(|argument| shell_quote(argument))
        .collect::<Vec<_>>()
        .join(" ");

    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o"])
        .arg(format!("ConnectTimeout={ssh_connect_timeout_seconds}"))
        .arg("--")
        .arg(ssh_target(server_ip))
        .arg(remote_command)
        .output()?;
    if !output.status.success() {
        return Err(format!("SSH/Docker command failed with status {}", output.status).into());
    }
    let container_id = parse_container_id(&output.stdout)?;

    if let Err(error) = increment_container_count(server_ip) {
        eprintln!("warning: container was created, but its load count was not updated: {error}");
    }
    Ok((server_ip, container_id))
}

fn open_database(path: &str) -> Result<Connection, Box<dyn Error>> {
    let database = Connection::open(path)?;
    initialize_database(&database)?;
    Ok(database)
}

fn initialize_database(database: &Connection) -> Result<(), rusqlite::Error> {
    database.execute_batch(
        "CREATE TABLE IF NOT EXISTS user_containers (
            container_id TEXT PRIMARY KEY,
            user_id TEXT NOT NULL,
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE INDEX IF NOT EXISTS idx_user_containers_user_id
            ON user_containers(user_id);",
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
