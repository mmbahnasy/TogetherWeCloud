import argparse
import re
import sqlite3
from contextlib import closing
from pathlib import Path


PROJECT_ROOT = Path(__file__).resolve().parent.parent


def configured_database_path(config_path):
    contents = config_path.read_text(encoding="utf-8")
    match = re.search(
        r"^CLOUD_DB_PATH:\s*(.*?)\s*(?:#.*)?$", contents, re.MULTILINE
    )
    if match is None:
        raise SystemExit(f"CLOUD_DB_PATH is missing from configuration: {config_path}")

    value = match.group(1).strip()
    if len(value) >= 2 and value[0] == value[-1] and value[0] in ("'", '"'):
        value = value[1:-1]
    if not value:
        raise SystemExit(f"CLOUD_DB_PATH must not be empty in configuration: {config_path}")
    path = Path(value)
    return path if path.is_absolute() else Path.cwd() / path


def main():
    parser = argparse.ArgumentParser(description="Create the TogetherWeCloud SQLite schema.")
    parser.add_argument(
        "--config",
        type=Path,
        default=PROJECT_ROOT / "configuration" / "config.yaml",
        help="configuration YAML file",
    )
    parser.add_argument(
        "--db",
        type=Path,
        help="override database file path from configuration",
    )
    arguments = parser.parse_args()
    database_path = arguments.db or configured_database_path(arguments.config)

    database_existed = database_path.exists()
    database_path.parent.mkdir(parents=True, exist_ok=True)
    with closing(sqlite3.connect(database_path)) as connection:
        connection.execute("PRAGMA foreign_keys = ON")
        with connection:
            connection.execute(
                "CREATE TABLE IF NOT EXISTS user_containers ("
                "container_id TEXT PRIMARY KEY, "
                "user_id TEXT NOT NULL, "
                "created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)"
            )
            connection.execute(
                "CREATE INDEX IF NOT EXISTS idx_user_containers_user_id "
                "ON user_containers(user_id)"
            )
            connection.execute(
                "CREATE TABLE IF NOT EXISTS user_vlans ("
                "user_id TEXT PRIMARY KEY, "
                "vlan_id INTEGER NOT NULL UNIQUE "
                "CHECK (vlan_id BETWEEN 100 AND 4094))"
            )
            connection.execute(
                "CREATE TABLE IF NOT EXISTS container_networks ("
                "container_id TEXT PRIMARY KEY, "
                "user_id TEXT NOT NULL, "
                "vlan_id INTEGER NOT NULL, "
                "ip_address TEXT NOT NULL UNIQUE, "
                "FOREIGN KEY (container_id) REFERENCES user_containers(container_id), "
                "FOREIGN KEY (user_id) REFERENCES user_vlans(user_id))"
            )
            connection.execute(
                "CREATE INDEX IF NOT EXISTS idx_container_networks_vlan "
                "ON container_networks(vlan_id)"
            )
    action = "Updated schema in" if database_existed else "Created empty database:"
    print(f"{action} {database_path}")


if __name__ == "__main__":
    main()
