# TogetherWeCloud

A REST API that creates Docker containers on the least-loaded configured
server. It connects through the local `ssh` executable, so SSH keys or an SSH
agent must already be configured for each server.

## Configuration

The program reads [configuration/config.yaml](configuration/config.yaml) by default.
Update its settings and replace the example IP addresses with your server
addresses. The `servers` list contains IP addresses; SSH uses your local SSH
configuration and credentials:

```yaml
host: 127.0.0.1
port: 3000
monitor_interval_minutes: 30
ssh_connect_timeout_seconds: 5
CLOUD_DB_PATH: cloudDB/togetherwecloud.sqlite3
servers:
  - 192.0.2.10
  - 192.0.2.11
```

## REST API

Start the server:

```sh
cargo run
```

The host, port, server-monitor refresh interval, SSH connection timeout, and
server list are configured in this YAML file. To use a different config file,
set `TOGETHER_WE_CLOUD_CONFIG` to its path.

Available endpoints:

- `GET /health` - reports API health
- `GET /servers` - reports container counts and server errors
- `POST /containers` - creates a container on the least-loaded server and
  stores its Docker-generated ID against the requesting user in SQLite

Check the server:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/servers
```

Create a container:

```sh
curl -X POST http://127.0.0.1:3000/containers \
  -H 'Content-Type: application/json' \
  -d '{"user_id":"user-123","name":"demo","image":"nginx:latest"}'
```

A successful request returns the Docker-generated unique container ID and the
server selected for the container, plus its per-user network assignment:

```json
{
  "container_id": "0123456789abcdef...",
  "name": "demo",
  "image": "nginx:latest",
  "server": "192.0.2.10",
  "vlan_id": 100,
  "ip_address": "10.0.0.1"
}
```

The shared SQLite database configured by `CLOUD_DB_PATH` contains:

- `user_containers` — each created container and its owner.
- `user_vlans` — one persistent, unique VLAN assignment per user.
- `container_networks` — each container's VLAN and static IP assignment.

To create the empty schema without starting the API, run
`python scripts/create_db.py`; it reads `CLOUD_DB_PATH` from
`configuration/config.yaml`. Pass `--db <path>` to override the database file
or `--config <path>` to use another configuration file. The script creates
missing tables and indexes without deleting existing records.

Containers run with Docker networking disabled and attach their `eth0`
interface to the OVS bridge `br0`. Each user receives a persistent VLAN from
100–4094; all of that user's containers use the same VLAN. A distinct static
`/20` subnet is assigned per VLAN from `10.0.0.0/8`, and each container receives
a unique IP from its user's subnet. No gateway is configured, so this provides
same-user container connectivity but not access to other networks or the
internet. Every server must have OVS installed, a configured `br0`, Docker
access for the SSH account, non-interactive `sudo` access for OVS and network
commands, and VLANs 100–4094 allowed on the network trunk. See
[doc/DEBIAN_13_OVS_SETUP.md](doc/DEBIAN_13_OVS_SETUP.md) for Debian 13 server
preparation.

Run with a custom config file:

```sh
TOGETHER_WE_CLOUD_CONFIG=/path/to/config.yaml \
cargo run
```

The program starts a background monitor that runs `docker ps -a --quiet` over
SSH on every configured server. It counts all containers, including stopped
ones, stores the results in shared memory, and refreshes them at the configured
`monitor_interval_minutes` interval. The first
container creation waits for the initial scan, then selects the least-loaded
server from the successful results. Servers that cannot be queried are skipped
with a warning; if none can be queried, creation reports an error. A successful
creation increments that server's in-memory count. Container counts are not
written back to the inventory.
