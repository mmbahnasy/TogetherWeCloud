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
- `POST /containers` - creates a container on the least-loaded server

Check the server:

```sh
curl http://127.0.0.1:3000/health
curl http://127.0.0.1:3000/servers
```

Create a container:

```sh
curl -X POST http://127.0.0.1:3000/containers \
  -H 'Content-Type: application/json' \
  -d '{"name":"demo","image":"nginx:latest"}'
```

A successful request returns the server selected for the container:

```json
{
  "name": "demo",
  "image": "nginx:latest",
  "server": "192.0.2.10"
}
```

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
