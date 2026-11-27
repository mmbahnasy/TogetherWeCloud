use std::{
    error::Error,
    net::IpAddr,
    process::Command,
    sync::{OnceLock, RwLock, mpsc},
    thread,
    time::Duration,
};

pub static SERVER_LOADS: OnceLock<RwLock<Vec<ServerLoad>>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct ServerLoad {
    pub ip: IpAddr,
    pub container_count: Result<usize, String>,
}

pub fn start_server_monitor(
    servers: Vec<IpAddr>,
    refresh_interval_minutes: u64,
    ssh_connect_timeout_seconds: u64,
) -> Result<mpsc::Receiver<()>, Box<dyn Error>> {
    let server_loads = SERVER_LOADS.get_or_init(|| RwLock::new(Vec::new()));
    let (ready_sender, ready_receiver) = mpsc::sync_channel(1);
    let refresh_interval = Duration::from_secs(refresh_interval_minutes * 60);

    thread::Builder::new()
        .name("server-load-monitor".to_owned())
        .spawn(move || {
            let mut ready_sender = Some(ready_sender);
            loop {
                let current_loads = servers
                    .iter()
                    .copied()
                    .map(|ip| ServerLoad {
                        ip,
                        container_count: query_container_count(ip, ssh_connect_timeout_seconds),
                    })
                    .collect();

                match server_loads.write() {
                    Ok(mut loads) => *loads = current_loads,
                    Err(_) => {
                        eprintln!("error: server load data was poisoned");
                        return;
                    }
                }

                if let Some(sender) = ready_sender.take() {
                    let _ = sender.send(());
                }
                thread::sleep(refresh_interval);
            }
        })?;

    Ok(ready_receiver)
}

fn query_container_count(ip: IpAddr, ssh_connect_timeout_seconds: u64) -> Result<usize, String> {
    let output = Command::new("ssh")
        .args(["-o", "BatchMode=yes", "-o"])
        .arg(format!("ConnectTimeout={ssh_connect_timeout_seconds}"))
        .arg("--")
        .arg(ssh_target(ip))
        .args(["docker", "ps", "-a", "--quiet"])
        .output()
        .map_err(|error| format!("could not run ssh for {ip}: {error}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "ssh/docker ps failed for {ip} with status {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    Ok(count_containers(&output.stdout))
}

pub fn count_containers(output: &[u8]) -> usize {
    String::from_utf8_lossy(output)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count()
}

fn ssh_target(ip: IpAddr) -> String {
    match ip {
        IpAddr::V4(address) => address.to_string(),
        IpAddr::V6(address) => format!("[{address}]"),
    }
}
