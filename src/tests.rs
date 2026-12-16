use super::*;
use crate::{config::Config, monitor::count_containers};

#[test]
fn shell_quote_preserves_arguments_as_one_remote_shell_word() {
    assert_eq!(shell_quote("plain-value"), "'plain-value'");
    assert_eq!(
        shell_quote("a'b; touch /tmp/nope"),
        "'a'\\''b; touch /tmp/nope'"
    );
    assert_eq!(shell_quote(""), "''");
}

#[test]
fn chooses_least_loaded_reachable_server() {
    let loads = [
        ServerLoad {
            ip: "192.0.2.1".parse().unwrap(),
            container_count: Ok(1),
        },
        ServerLoad {
            ip: "192.0.2.2".parse().unwrap(),
            container_count: Ok(0),
        },
        ServerLoad {
            ip: "192.0.2.3".parse().unwrap(),
            container_count: Err("connection refused".to_owned()),
        },
    ];
    assert_eq!(
        select_server(&loads).unwrap(),
        "192.0.2.2".parse::<IpAddr>().unwrap()
    );
}

#[test]
fn counts_non_empty_docker_output_lines() {
    assert_eq!(count_containers(b"container-1\n\ncontainer-2\n"), 2);
}

#[test]
fn parses_docker_container_id() {
    let id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    assert_eq!(
        parse_container_id(format!("{id}\n").as_bytes()).unwrap(),
        id
    );
    assert!(parse_container_id(b"not-a-container-id\n").is_err());
}

#[test]
fn stores_distinct_container_ids_for_their_users() {
    let database = rusqlite::Connection::open_in_memory().unwrap();
    initialize_database(&database).unwrap();
    store_container_id(&database, "user-1", "container-1").unwrap();
    store_container_id(&database, "user-1", "container-2").unwrap();
    store_container_id(&database, "user-2", "container-3").unwrap();

    let mut statement = database
        .prepare(
            "SELECT container_id FROM user_containers WHERE user_id = ?1 ORDER BY container_id",
        )
        .unwrap();
    let ids = statement
        .query_map(["user-1"], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();

    assert_eq!(ids, ["container-1", "container-2"]);
}

#[test]
fn yaml_config_contains_valid_settings_and_server_inventory() {
    let config: Config =
        serde_yaml::from_str(include_str!("../configuration/config.yaml")).unwrap();
    config.validate().unwrap();
    assert_eq!(config.servers.len(), 2);
}

#[test]
fn rejects_config_with_zero_monitor_interval() {
    let config: Config = serde_yaml::from_str(
        "host: 127.0.0.1\nport: 3000\nmonitor_interval_minutes: 0\nssh_connect_timeout_seconds: 5\nCLOUD_DB_PATH: cloudDB/togetherwecloud.sqlite3\nservers:\n  - 192.0.2.10\n",
    )
    .unwrap();
    assert_eq!(
        config.validate(),
        Err("monitor_interval_minutes must be a positive value that fits in seconds")
    );
}

#[test]
fn reports_when_no_server_is_reachable() {
    let loads = [ServerLoad {
        ip: "192.0.2.1".parse().unwrap(),
        container_count: Err("connection refused".to_owned()),
    }];
    assert!(
        select_server(&loads)
            .unwrap_err()
            .contains("192.0.2.1: connection refused")
    );
}
