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

    if database_path.exists():
        with closing(sqlite3.connect(database_path)) as connection:
            table = connection.execute(
                "SELECT name FROM sqlite_master "
                "WHERE type = 'table' AND name = 'user_containers'"
            ).fetchone()
        if table is None:
            raise SystemExit(
                f"Database already exists but has no user_containers table: {database_path}"
            )
        print(f"Database already exists; left unchanged: {database_path}")
        return

    database_path.parent.mkdir(parents=True, exist_ok=True)
    with closing(sqlite3.connect(database_path)) as connection:
        with connection:
            connection.execute(
                "CREATE TABLE user_containers ("
                "container_id TEXT PRIMARY KEY, "
                "user_id TEXT NOT NULL, "
                "created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP)"
            )
            connection.execute(
                "CREATE INDEX idx_user_containers_user_id "
                "ON user_containers(user_id)"
            )
    print(f"Created empty database: {database_path}")


if __name__ == "__main__":
    main()
