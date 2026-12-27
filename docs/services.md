# Run the embedding server as a service

<p>
  <a href="../README.md">Home</a> ·
  <a href="setup.md">Setup</a> ·
  <a href="commands.md">Commands</a> ·
  <a href="http.md">HTTP API</a> ·
  <strong>Services</strong> ·
  <a href="../BENCHMARK.md">Benchmarks</a>
</p>

| Platform | Template | Jump to |
| :--- | :--- | :--- |
| **macOS** | `deploy/launchd/com.dotcommander.semlar.plist` | [launchd user agent](#macos-launchd-user-agent) |
| **Linux** | `deploy/systemd/semlar.service` | [systemd user unit](#linux-systemd-user-unit) |
| **Docker** | `deploy/docker/compose.yaml` | [Docker and Compose](#docker-and-compose) |

The templates in `deploy/` start `semlar serve --preload` with persistent model storage. Install a model before starting a service. Preload fails with a nonzero exit when the default model cannot load, so repair or reinstall its assets before restarting. Each host endpoint binds to `127.0.0.1:8787`. Embedding endpoints work without PostgreSQL. Indexed search still requires its configured PostgreSQL database.

The native templates select `potion-base-32M` and explicitly set its asset directory under `$HOME/.local/share/sem-rs/models/`. If you change the model, change both `SEMLAR_MODEL` and `SEMLAR_MODEL_DIR` in the template and prepare the matching assets. Explicit directory settings also override a saved `model_dir` configuration.

## macOS launchd user agent

Run these commands from the Semlar checkout. The CLI must be installed at `$HOME/.local/bin/semlar`. Prepare the model in the same storage location used by the agent.

```sh
XDG_DATA_HOME="$HOME/.local/share" "$HOME/.local/bin/semlar" model install
mkdir -p "$HOME/Library/LaunchAgents" "$HOME/Library/Logs/semlar"
sed "s|@HOME@|$HOME|g" deploy/launchd/com.dotcommander.semlar.plist \
  > "$HOME/Library/LaunchAgents/com.dotcommander.semlar.plist"
plutil -lint "$HOME/Library/LaunchAgents/com.dotcommander.semlar.plist"
```

The `@HOME@` placeholder must be replaced with your absolute home directory. For a home path containing `&` or `|`, edit the template paths directly or escape those characters in the `sed` replacement. XML characters in a home path also require XML escaping.

Start the installed user agent in your logged-in GUI session.

```sh
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.dotcommander.semlar.plist"
curl --fail http://127.0.0.1:8787/ready
launchctl print "gui/$(id -u)/com.dotcommander.semlar"
tail -f "$HOME/Library/Logs/semlar/stdout.log" "$HOME/Library/Logs/semlar/stderr.log"
```

The agent starts at login after registration. It retries failed exits with a ten-second throttle. Stop and unregister it with the following command. Keep the installed plist to start it again with `bootstrap`.

```sh
launchctl bootout "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.dotcommander.semlar.plist"
```

## Linux systemd user unit

Install the CLI at `$HOME/.local/bin/semlar`, then prepare the model and unit from the checkout.

```sh
XDG_DATA_HOME="$HOME/.local/share" "$HOME/.local/bin/semlar" model install
mkdir -p "$HOME/.config/systemd/user"
cp deploy/systemd/semlar.service "$HOME/.config/systemd/user/semlar.service"
systemd-analyze --user verify "$HOME/.config/systemd/user/semlar.service"
systemctl --user daemon-reload
systemctl --user enable --now semlar.service
curl --fail http://127.0.0.1:8787/ready
```

The service starts with the user's systemd session. A login session with a running user manager is required. Inspect its status and journal, or stop and disable it.

```sh
systemctl --user status semlar.service
journalctl --user -u semlar.service -f
systemctl --user disable --now semlar.service
```

After repairing model assets, run `systemctl --user restart semlar.service`. The unit retries failed exits every ten seconds.

## Docker and Compose

The Dockerfile builds the checkout with Rust 1.100.1 and the committed Cargo lockfile. It uses `scripts/release-rustc` and release path remapping to normalize embedded build paths. It runs as UID/GID 10001. Compose publishes port 8787 on host loopback and stores models in the `models` named volume. The server binds to the container network so Docker can forward the host connection.

Run these commands from the checkout root. Build once and install the pinned model into the persistent volume before starting the server.

```sh
docker compose -f deploy/docker/compose.yaml build
docker compose -f deploy/docker/compose.yaml run --rm semlar model install
docker compose -f deploy/docker/compose.yaml up -d
curl --fail http://127.0.0.1:8787/ready
docker compose -f deploy/docker/compose.yaml ps
docker compose -f deploy/docker/compose.yaml logs -f semlar
```

The image includes curl for its readiness healthcheck. Model downloads use Semlar's native installer. To change the default model, set both model environment variables in the Dockerfile or Compose service, install that model through a one-off `model install --model NAME` command, and recreate the service.

Stop the service and retain model storage with the following command.

```sh
docker compose -f deploy/docker/compose.yaml down
```

## Readiness and shutdown

`GET /health` reports process liveness and the default model's load state. `GET /ready` loads or reuses the default encoder and returns HTTP 200 when it can serve embeddings. HTTP 503 includes an error describing the asset repair needed. A ready response establishes embedding availability independently of the indexed database.

All three templates preload before opening the listening socket. During startup, clients may receive a connection failure until preload finishes. After startup, use `/ready` for traffic checks and `/health` for process diagnostics. Docker probes `/ready` every thirty seconds after its startup grace period.

The service managers send `SIGTERM` and allow thirty seconds for shutdown. The stop commands above remove automatic restart for the stopped instance. Service installation and activation are operator actions.
