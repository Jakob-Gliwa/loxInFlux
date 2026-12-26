# loxInFlux

[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](https://opensource.org/licenses/MIT)
![Docker Pulls](https://img.shields.io/docker/pulls/acidcliff/loxinflux)
![GitHub Actions Workflow Status](https://img.shields.io/github/actions/workflow/status/jakob-gliwa/loxInFlux/ci.yml)
[![Static Badge](https://img.shields.io/badge/get_it-on_Docker_Hub-blue)](https://hub.docker.com/r/acidcliff/loxinflux)

> ⚠️ This project is in no way affiliated with Loxone, software, company or its developers.

loxInFlux collects metrics from your Loxone Miniserver and forwards them to
Telegraf as Influx line protocol, so you can store and visualize your smart home
data in InfluxDB or any other output Telegraf supports.

Since **0.5.0** loxInFlux is a single Rust binary (no Python runtime). It uses
[loxwebsocket](https://github.com/Jakob-Gliwa/loxwebsocketclient-rs) **0.7.1**
for the Miniserver connection and writes over UDP, TCP, MQTT 3.1.1 (QoS 0) or
execd/stdout. The last Python release is
[0.3.0](https://github.com/Jakob-Gliwa/loxInFlux/releases/tag/v0.3.0).

- Visualized controls (visible and with a category, or linked to one) are
  streamed through the Miniserver WebSocket.
- All other controls are polled by the grabber at a fixed interval.
- There is no GUI and no per-field selection. Filtering beyond the basic type and
  UUID lists below is left to Telegraf's processors and aggregators.

```mermaid
graph LR
    A[Loxone Miniserver] -->|WebSocket events and polling| B[loxInFlux]
    B -->|UDP/TCP/MQTT/execd| C[Telegraf]
    C -->|Write| D[InfluxDB]
    D -->|Query| E[Grafana]
```

## Breaking changes in 0.7.0

**The Miniserver user needs the right to Loxone Config** (an admin user).
Firmware 17.3.12.11 hands the deployed configuration only to a token with that
right, and loxInFlux asks for it when it logs in. A user without it stops at
startup with an error that says so. If your user already has that right, there
is nothing to change.

## Breaking changes in 0.6.0

**Read this before you pull `:latest`.** The data written to InfluxDB has the
same schema as 0.5. What changed is the connection to the Miniserver: the
default (`miniserver.tls = "auto"`) now always uses **verified TLS on port 443**,
whatever `port` says, with no fallback to http.

A Generation 2 Miniserver that is reachable on port 443 and has a valid Loxone
certificate needs no change. Adjust `[miniserver]` in these cases:

| Your setup | Set |
| --- | --- |
| Generation 1 Miniserver (no TLS) | `tls = "off"` and `port = 80` (or its http port) |
| TLS on another port (port forwarding) | `tls = "loxonecloud"` and that `port` |
| Offline Miniserver with an expired certificate | `tls = "loxonecloud-offline"` and `serial` |
| Your own certificate (reverse proxy, CA) | `tls = "webpki"` or `"pinned"` |

Accepting any certificate is no longer possible. Also mount the config directory
writable (drop `:ro`), so that loxInFlux can save the serial and certificate key
it learns; with a read-only mount it keeps running and logs the two lines to add
by hand. Details: [Miniserver TLS](#miniserver-tls). To stay on the old
behaviour, pin `acidcliff/loxinflux:0.5`.

## Breaking changes in 0.5.0

**Read this before you pull `:latest`.** Your existing `config.toml` loads
unchanged, but the data that reaches InfluxDB is different. If you are not ready
to migrate, pin `acidcliff/loxinflux:0.3` (or `:0.3.0`) in your compose file.

1. **Every number is written as a float.** `42` is written as `42.0`, never as
   the integer `42i`, and `21.2` is never truncated to `21`. This is the fix
   discussed in [PR #6](https://github.com/Jakob-Gliwa/loxInFlux/pull/6).
   InfluxDB fixes a field's type per shard when it is first written. Fields that
   0.3 already stored as integers (or strings) will reject the new float values
   with `field type conflict`, and those points are dropped. Before switching,
   either:
   - **migrate your history with
     [loxInFlux-migration-helper](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper)**
     (recommended). It copies the existing bucket into a new one with exactly
     the conversions of 0.5 (floats, units, `__text__` fields), verifies every
     series, catches up the last hours and swaps the bucket names, so Grafana
     and Telegraf keep using the same bucket name. The original stays as an
     archive bucket. Step by step:
     [switchover guide](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper/blob/main/docs/switchover.md),
   - write to a **fresh bucket** and query the old one for history, or
   - **migrate the existing field types** in place. BetaWayOfLife shared an
     in-place, month-by-month
     [migration script for InfluxDB v2](https://gist.github.com/BetaWayOfLife/69eefad3cf5a0e97bc3251c03fc6d898)
     in PR #6. Back up first and stop loxInFlux while it runs.

   loxInFlux never rewrites stored history itself.
2. **Numbers with units become floats.** `523ppm`, `0.5A`, `19.8°` and `-331 W`
   are written as `523.0`, `0.5`, `19.8` and `-331.0`
   (cf. [PR #5](https://github.com/Jakob-Gliwa/loxInFlux/pull/5)). Dates, times,
   comma decimals and sentences that merely start with a number stay text.
   If your Telegraf processors already extract units, set
   `processing.parse_numeric_units = false`.
3. **Text goes into its own field.** Genuine strings are written to
   `__text__<field>` (for example `__text__Default`), so a field never mixes
   numbers and text. Empty values and Loxone placeholders such as `<v.i>` are
   dropped and counted instead of being written.
4. **Python is gone.** The image is `FROM scratch` with a single static binary
   (about 4 MB compressed instead of 59 MB). There is no shell in the container,
   so `docker exec … sh` no longer works; logs still go to `docker logs`. The old
   `docker-entrypoint.sh` no longer exists. `loxInFlux` stays available as an
   alias, and `CONFIG_DIR`, `LOG_LEVEL`, `--config-dir` and `--log-level` work
   as before.
5. **Nothing is stored on disk any more.** The Miniserver configuration contains
   the complete program, including users and credentials. 0.5 keeps it in memory
   only and downloads it again on every start, so the `/app/data` mount is no
   longer needed. `[paths]`, `--data-dir` and `DATA_DIR` are ignored with a
   warning. 0.3 left `sps_*.xml` and `LoxAPP3.json` there and never deleted old
   versions; delete those files (and a `configuration-cache.json` from 0.5
   experimental builds) once you no longer need to roll back.
6. **New health and metrics endpoint on port 9108** with a Docker healthcheck,
   see [Health and metrics](#health-and-metrics).
7. **Deprecated keys warn.** `telegraf.round_floats` and `telegraf.round_decimals`
   never had an effect; they now log a deprecation warning. Rounding is
   configured with `general.round_floats` and `general.rounding_precision`.

To keep the 0.3 handling of text, empty values and placeholders, see
[the compatibility settings](docs/history-audit.md#processing-policy-from-pr-5).
Integer output and truncation cannot be restored. The full upgrade procedure,
including a pilot run and rollback, is in [docs/migration.md](docs/migration.md#upgrading-from-03-to-05).

## Quick start

```sh
# 1. Get the configuration template
mkdir -p config
curl -o config/config.toml https://raw.githubusercontent.com/Jakob-Gliwa/loxInFlux/main/config/default_config.toml

# 2. Edit config/config.toml (Miniserver and Telegraf addresses and credentials)

# 3. Check the configuration, then run it
docker run --rm -v "$PWD/config:/app/config:ro" acidcliff/loxinflux:latest --check-config
docker run -d \
  --name loxinflux \
  -e TZ="<your timezone>" \
  -v "$PWD/config:/app/config" \
  -p 9108:9108 \
  --restart unless-stopped \
  acidcliff/loxinflux:latest
```

The config directory is mounted writable: on the first TLS connection
loxInFlux writes the Miniserver's serial and certificate key into
`config.toml` (see [Miniserver TLS](#miniserver-tls)). With `:ro` it keeps
working and logs what to enter by hand instead.

The `-p 9108:9108` mapping is only needed if something outside the container
(Prometheus, Uptime Kuma) should reach the health and metrics endpoint. The
configuration download needs a Miniserver user with the right to Loxone Config
(an admin user): since firmware 17.3.12.11 the Miniserver hands the deployed
configuration only to a token with that right. loxInFlux asks for it when it
logs in, so a user without it stops at startup with an error that says so,
instead of failing on the download. Such a token also carries the Miniserver's
admin rights, so keep `config.toml` private. The password
never goes over HTTP: the WebSocket session logs in with an encrypted token, and
each configuration request is authenticated with a one-time hash of that token,
which the Miniserver accepts once; the token itself comes back encrypted too.
By default (`tls = "auto"`) loxInFlux always connects with verified TLS on
port 443, whatever `miniserver.port` says. Plain HTTP (`tls = "off"`, needed
for a Generation 1 Miniserver) exposes no reusable credential to someone who
only listens, but it does not stand up to someone who can intercept the
traffic (ARP or DNS spoofing on the LAN): without TLS nothing authenticates the
Miniserver's public key, so an interceptor can relay the login and obtain the
full-access user's token. Values and the configuration file cross the network
readable as well. Use it only on a network you trust. The version check (at startup and every
`general.config_refresh_interval`) runs over the encrypted WebSocket session; the
configuration is downloaded only at startup and when it changed. At startup the
WebSocket connects first, so its initial values wait in the input queue
(`telegraf.queue_capacity`) until the configuration is loaded.

### Image tags

| Tag | Content |
| --- | --- |
| `latest`, `0.7`, `0.7.2` | Latest stable release |
| `0.6`, `0.6.0` | Previous release, for firmware before 17.3.12.11 |
| `0.5`, `0.5.0` | Without verified TLS |
| `0.3`, `0.3.0` | Last Python release |
| `experimental` | Current `main`, not released yet |
| `experimental-<branch>`, `experimental-<sha>` | Builds of a branch or commit for testing |

Images are published for `linux/amd64` and `linux/arm64`. They contain only the
statically linked binary (built with musl for the baseline CPU of each
architecture, so any x86-64 machine and any 64-bit Raspberry Pi works); the
Mozilla roots for TLS are compiled in. To inspect the container from the outside, use
`docker logs loxinflux`, `curl http://HOST:9108/health` or `/metrics`.

## Configuration

Configuration is a TOML file, `config/config.toml` by default. Start from
[config/default_config.toml](config/default_config.toml). CLI arguments override
environment variables; `--config-file` accepts an explicit file. Logs go to
stderr.

```toml
[general]
grabber = true            # poll controls that are not visualized
grabber_interval = 300    # seconds
grabber_rate_limit = 900  # max grabber commands per second, 0 = unlimited
round_floats = false      # keep the full received precision
rounding_precision = 5    # decimal places when round_floats = true

[miniserver]
host = "192.168.1.100"
port = 443                # ignored under tls = "auto" (always 443); 80 for tls = "off"
tls = "loxonecloud"       # see "Miniserver TLS"; "off" for plain http
serial = ""               # learned on the first connection, then enforced
cert_sha256 = ""          # written by loxInFlux; your own pin only with tls = "pinned"
user = "user"             # needs the right to Loxone Config (admin), see Quick start
password = "password"
visu_password = "visupassword"  # only for visualization-password secured controls

[telegraf]
host = "192.168.1.101"
port = 8086
protocol = "udp"          # "udp", "tcp", "mqtt" or "execd"

[telegraf.mqtt]           # only for protocol = "mqtt"
host = "192.168.1.102"
port = 1883
topic = "loxone/metrics"
client_id = "loxinflux"
# tls = true              # encrypt the broker connection (usually port 8883)
# ca_file = "ca.pem"      # trust only this CA, e.g. for a self-signed broker
```

MQTT credentials travel in cleartext unless `tls = true`. With TLS on and no
`ca_file`, the broker needs a certificate from a public CA (Mozilla roots).
With `ca_file` (PEM, relative to the config directory), only that CA is
trusted. Either way the certificate must name the configured `host`; for an
IP address that means an IP entry in its subjectAltName.

### Miniserver TLS

`miniserver.tls` decides how the connection to the Miniserver is secured:

| mode | for | what is checked |
| --- | --- | --- |
| `loxonecloud` | a Generation 2 Miniserver reached by IP, the usual case | the public chain, and the name `*.<serial>.dyndns.loxonecloud.com` against `serial` |
| `loxonecloud-offline` | a Generation 2 Miniserver kept without internet access | as `loxonecloud`, and an expired certificate passes with the one key in `cert_sha256` |
| `webpki` | a certificate from a public CA uploaded in Loxone Config | the public chain, and the name against `host`, which then has to be that name |
| `pinned` | a certificate you uploaded that no public CA vouches for | only the public key, against `cert_sha256`; issuer and expiry do not matter |
| `off` | a Generation 1 Miniserver without TLS | nothing: plain `ws://` and `http://` |
| `auto` | the default when the field is missing, also for configurations from before 0.6 | always `loxonecloud` on port 443; a different `port` is ignored with a warning (`port = 443` silences it), never a fallback to http. `tls_verify = true` makes it `webpki`, as before |

`auto` never falls back to plain http when 443 does not answer: anyone able to
block 443 could otherwise force the unencrypted login. A Generation 1
Miniserver needs `tls = "off"` with its `port`; TLS on a port other than 443
(port forwarding) needs `tls = "loxonecloud"` with that port. A failed
connection under `auto` says so.

Settings that contradict each other (a TLS mode on port 80, `cert_sha256`
under `webpki`, `pinned` without a fingerprint) stop loxInFlux at startup with
what to change, and a refused certificate is reported with its likely cause.

**`loxonecloud`.** A Miniserver presents a public Let's Encrypt certificate for
`*.<serial>.dyndns.loxonecloud.com`, so loxInFlux checks the chain against the
public roots and the name against the Miniserver's serial number rather than
the address it dialled. That survives the renewal every few months, and no
certificate but the one issued for that Miniserver passes. Leave `serial` empty
and it is learned on the first connection and written to `config.toml` at once,
with a warning in the log that names it: compare it with the serial on the
device or in Loxone Config. Until then any valid Loxone Cloud certificate is
accepted, so on an untrusted network enter it yourself (twelve hex digits; `:`
and `-` are ignored). The host running loxInFlux needs a correct clock.

Each time a certificate passes, loxInFlux writes the fingerprint of its key to
`cert_sha256`. Nothing checks against it while the certificate is valid; it is
there for the day it is not.

**`loxonecloud-offline`.** A Miniserver without internet access cannot renew
its certificate, which expires after at most 90 days. This mode checks
everything `loxonecloud` does and then accepts the expired certificate, but
only if its key is the one in `cert_sha256`, the key of the last certificate
that passed in full. An expired certificate with any other key is refused, and
each acceptance is logged as a warning. If loxInFlux never saw the certificate
while it was valid, the first expired one with the right chain and serial is
accepted once and its key written down. For that first contact `serial` is
required (from the device or Loxone Config): without it, or a key on file,
loxInFlux refuses to start in this mode. What this mode gives up is the expiry date: a key copied off the
Miniserver stays good for as long as it is set. If it refuses an expired
certificate, the key is not the one on file, which is what an attack looks
like; clear `cert_sha256` only if you know why the key changed (Miniserver
replaced or reset).

**`pinned`.** For a certificate of your own that no public CA issued, pin its
key. Take the fingerprint from the certificate file you uploaded in Loxone
Config (the Miniserver's own certificate first in it):

```sh
openssl x509 -in miniserver-cert.pem -pubkey -noout \
  | openssl pkey -pubin -outform der \
  | openssl dgst -sha256
```

and put the 64 hex digits into `cert_sha256` (colons are fine). loxInFlux never
writes that field under `pinned`. Do not read the fingerprint off the
connection (`openssl s_client`), least of all after loxInFlux refused a
certificate: whoever sits in between would be pinned for good. The file is the
one source they cannot have touched.

**Writing to `config.toml`.** Only `serial` (when empty) and `cert_sha256` (when
it changed) in `[miniserver]` are written, and only under `auto` (without
`tls_verify`), `loxonecloud` and `loxonecloud-offline`. The rest of the file, comments
included, stays as it is; the file is replaced through a temporary file in the
same directory and keeps its mode (written in place where the directory is not
writable). A read-only file is respected: if it cannot be written (`:ro` mount,
`chmod 444`, no permission), loxInFlux keeps running and logs the entries to
add by hand; until they are in the file, every start learns them afresh.

New in 0.5 (all optional; an existing config keeps the 0.3 write behavior
without them):

```toml
[processing]
parse_numeric_units = true
separate_text_fields = true

[monitoring]
enabled = true
listen = "0.0.0.0:9108"
```

### Grabber rate limit

Since firmware 17.3.11 the Miniserver closes the WebSocket with code 4020 when
commands arrive in a burst, and then blocks the client's IP for a while
([issue #11](https://github.com/Jakob-Gliwa/loxInFlux/issues/11)). Measurements
there saw no disconnect up to about 260 commands per second and a disconnect at
about 2,000. The grabber therefore sends at most `general.grabber_rate_limit`
commands per second (default 900), in addition to keeping at most
`grabber_concurrency` requests in flight. A VisuPwd-secured control costs two
commands. At 900 per second, 2,000 polled controls take a little over two
seconds per cycle.

If the log shows WebSocket reconnects right after a polling cycle starts, lower
the limit, for example to 250. `0` removes the limit.

### Filtering

Control types and UUIDs can be black- or whitelisted globally, or separately for
the WebSocket and the grabber. The template contains a recommended type
blacklist. Parent filters also apply to their child controls.

```toml
[filters]
type_blacklist = ["SWITCH", "PUSHBUTTON"]  # see default_config.toml for the full list

[filters.websocket]
uuid_blacklist = []

[filters.grabber]
uuid_whitelist = []
```

## Telegraf setup

Add the input matching `telegraf.protocol` (see also
[config/telegraf.example.conf](config/telegraf.example.conf)):

```toml
[[inputs.socket_listener]]
  service_address = "udp://:8086"   # or "tcp://:8086"
  data_format = "influx"

# MQTT:
# [[inputs.mqtt_consumer]]
#   servers = ["tcp://<host>:1883"]
#   topics = ["loxone/metrics"]
#   data_format = "influx"

# execd (metrics on stdout, logs on stderr with Telegraf's E!/W!/I! prefixes):
# [[inputs.execd]]
#   command = ["/usr/local/bin/loxinflux", "--config-dir", "/etc/loxinflux"]
#   signal = "none"
#   data_format = "influx"
```

Then add your output, for example InfluxDB v2:

```toml
[[outputs.influxdb_v2]]
  urls = ["http://<host>:8086"]
  token = "<token>"
  organization = "<org>"
  bucket = "<bucket>"
```

To drop unchanged values, see [Writing only changes](#writing-only-changes).
Telegraf's [final](https://github.com/influxdata/telegraf/tree/master/plugins/aggregators/final)
plugin remains useful for meters that change on every update.

## Data format

The measurement is the control's title from the Loxone config. Tags: `name`,
`description`, `uuid`, `subuuid`, `statstype`, `analog`, `type`, `unit`,
`category`, `room`, `visu`, `source` (`websocket` or `grabber`) and
`application=loxInFlux`; empty tags are omitted. Numeric fields are named
`Default`, `AQ`, `Q` or after the output or state. Every point carries a receive
timestamp in nanoseconds; outputs of one grabber response share it.
Example, with the tag set shortened:

```
Temperatur\ Küche,application=loxInFlux,category=Klima,room=Küche,source=websocket,type=InfoOnlyAnalog Default=21.5 1730745600000000000
```

> ⚠️ The tags are inspired by Stats4Lox. If you continue a Stats4Lox history,
> use Telegraf processors to remap data where necessary.

## Precision and compatibility

Numbers stay `f64` through parsing, normalization and serialization, including
whole numbers. Without rounding, the shortest decimal representation round-trips
to the same binary float. `general.round_floats` still applies when set; the new
template turns it off.

- WebSocket filters also apply to dynamically discovered state updates.
- WebSocket text states (type 3) are handled as well as numeric states (type 2).
- `VirtualTextIn` is never polled: its `all` command would write text into it.
- Daytimer and weather tables were not exported by 0.3 and are not mapped.
- Unknown keys at the top level and directly under `[telegraf]` or `[filters]`
  log a deprecation warning and are ignored; they will be rejected in a future
  version. Invalid values of supported settings fail validation.

## Writing only changes

Let Telegraf drop unchanged values with its
[dedup processor](https://github.com/influxdata/telegraf/tree/master/plugins/processors/dedup):

```toml
[[processors.dedup]]
  dedup_interval = "3600s"
  [processors.dedup.tagpass]          # loxInFlux only; keep this last
    application = ["loxInFlux"]
```

`dedup` creates no points of its own. Once `dedup_interval` has passed, it lets
the next value that arrives through. Polled controls arrive every polling
interval, so they are written at least that often; a value the Miniserver only
pushes when it changes is not repeated. A line that carries only a field its
series has not had before (a state turning from a number into text, say) is
held back until the interval has passed.

### Deprecated: `only_on_change` and `heartbeat_interval`

loxInFlux can still do this itself with `processing.only_on_change = true` and
`processing.heartbeat_interval`, but both **will be removed in a future
version** and log a warning. Delete them from `config.toml` and add the block
above to `telegraf.conf`, with your heartbeat interval as `dedup_interval`.
Until they are gone they behave as before: comparison per UUID, source and
field after optional rounding, and a timer that re-sends unchanged values while
the WebSocket session is healthy.

Polling still happens every `general.grabber_interval`: suppressing writes
reduces database volume, not requests to the Miniserver.
`drop_redundant_default = true` drops a numeric `Default` only when another
numeric output has exactly the same value; it is off by default because equal
values do not prove that two outputs measure the same quantity.

## Health and metrics

Default address `0.0.0.0:9108`, configurable in `[monitoring]`.

| Endpoint | Meaning |
| --- | --- |
| `/health`, `/ready` | 200 when dependencies work; isolated unreadable poll responses report `degraded: true`. Connection or authentication errors, or a completely unreadable polling cycle, return 503. |
| `/live` | HTTP server is running, including during startup |
| `/metrics` | Prometheus text exposition, prefix `loxinflux_` |

For Uptime Kuma, point an HTTP monitor at `http://HOST:9108/health` and expect
status 200. The Docker healthcheck runs `loxinflux --healthcheck`, no curl
needed. If you disable monitoring, disable the container healthcheck as well.
A Prometheus scrape example is in
[config/prometheus.example.yml](config/prometheus.example.yml).

Malformed Miniserver JSON is parsed strictly first. A bounded fallback repairs
unescaped JSON objects or arrays inside sensor strings (for example an EMS-ESP
status string) and literal control characters in those strings, then validates
the result again. An unrecoverable response clears that control's cached
observations and increments `loxinflux_grabber_data_errors_total`; other
controls continue. Repairs are counted in `loxinflux_grabber_json_repaired_total`.

Counters cover received, written, filtered, invalid, unchanged and dropped values,
written points and bytes, heartbeats, output errors, grabber requests and errors,
configuration reloads and WebSocket reconnects. Gauges expose queue depth and
capacity, control counts, readiness, uptime and the last receive and write times.
Metrics carry no UUID or name labels.

`values_written_total` counts fields handed to the transport, not database
commits. UDP cannot confirm a receiver; TCP and MQTT QoS 0 cannot confirm storage
in InfluxDB. Monitor Telegraf and database errors separately.

## Logging

Logs go to stderr. Set the level with `[logging] level`, `LOG_LEVEL` or
`--log-level`. `RUST_LOG` takes precedence; `RUST_LOG=loxinflux=debug` shows
loxInFlux's debug output without that of the HTTP libraries.

Each problem is logged with its full cause, its target and, once resolved, how
long it lasted. Values received over the WebSocket and successful writes are
never logged individually.

| Event | Level | Message |
| --- | --- | --- |
| Output reachable at startup | INFO | `Output connected output=udp://telegraf:8094` |
| Output write failed, batch retained | WARN | `Output write failed; retaining batch and retrying output=… attempt=… error=…` |
| Output works again | INFO | `Output recovered failed_attempts=… outage_s=…` |
| WebSocket closed or lost | WARN | `WebSocket closed by Miniserver; …` or `WebSocket session lost without close frame; …` |
| WebSocket back | INFO | `WebSocket session restored outage_s=…` |
| Miniserver configuration loaded | INFO | `Loaded control routes … version=… previous=… trigger=startup\|periodic\|reconnect` |
| Configuration check failed or recovered | WARN / INFO | `Configuration refresh failed; …` / `Configuration check recovered failed_checks=…` |
| Polling cycle with errors | WARN | `Grabber cycle incomplete ok=… unreadable=… failed=… first_failures=…` (at most three, with the control's name, room and type) |
| Polling works again | INFO | `Grabber cycle recovered` |
| Malformed input | WARN | Once only; further cases count in `loxinflux_parse_errors_total` |
| loxInFlux stops on an error | ERROR | `loxInFlux stopped error=…`, exit code 1 |

At DEBUG, loxInFlux additionally logs every polling cycle, unchanged
configuration checks, and the file name, size, version source and parse time of
each configuration download.

## Delivery and performance

A single Tokio runtime handles all I/O. Values travel through a bounded in-memory
queue and are written in batches without waiting to fill a batch. TCP, stdout and
MQTT write batches; UDP packs complete points into datagrams of at most
`udp_max_bytes`. Existing configs without that key keep the 65507-byte maximum,
the new template uses 1400 bytes to avoid fragmentation. A single point larger
than the limit fails explicitly; use TCP for large multi-output controls.

MQTT sends a batch as one message, or as several, split between points, if it is
larger than 1 MB. That fits the default packet limits of Mosquitto and EMQX. A
broker with a lower limit disconnects on every attempt and the batch is retried;
lower `batch_size` or raise the broker's limit.

Transport errors retain the batch and retry it with its original timestamps, so a
partial TCP write may be replayed. If the queue fills up, loxInFlux counts the
loss and stops with an error instead of continuing with a silent gap. Increase
`queue_capacity`, fix the output, or reduce the volume. SIGTERM and SIGINT stop
the producers and drain the queue within `shutdown_timeout`.

Measurements are in [docs/performance.md](docs/performance.md) and the
[November optimization report](docs/optimization-2026-11-04.md).

## Building from source

Requires Rust 1.100 or newer.

```sh
cargo build --release --locked
target/release/loxinflux --config-dir config --check-config
target/release/loxinflux --config-dir config
```

Docker:

```sh
docker compose build
docker compose up -d
```

Behind a private CA, pass the CA bundle as a BuildKit secret instead of disabling
TLS: `docker build --secret id=build_ca,src=/path/to/ca-bundle.pem -t loxinflux:local .`

### Validation

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo bench --locked --bench pipeline
```

The tests run real encrypted WebSocket authentication against a fake Miniserver,
secured polling, reconnection, UDP/TCP/MQTT delivery, health, malformed
containers, precision regressions, filtering and deduplication. They do not
connect to real hardware or databases.

## Further documentation

- [Migration and source audit](docs/migration.md), including the upgrade from 0.3
- [loxInFlux-migration-helper](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper):
  moves the 0.3 history into the 0.5 schema, with a
  [switchover guide](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper/blob/main/docs/switchover.md)
- [Changelog](CHANGELOG.md)
- [Commit and PR regression audit](docs/history-audit.md) of the Python history
- [Relay audit](docs/relay-audit.md): fixes carried over from loxMqttRelay's Rust port
- [Final cross-repository audit](docs/final-audit.md)
- [Performance notes](docs/performance.md) and optimization reports
  ([first](docs/optimization-2026-11-04.md), [follow-up](docs/optimization-followup-2026-11-04.md))

## Credits and inspiration

- [The folks at Loxberry](https://github.com/mschlenstedt/Loxberry) /
  [Stats4Lox (NG)](https://github.com/mschlenstedt/LoxBerry-Plugin-Stats4Lox-NG):
  for the original idea of forwarding Miniserver data to Telegraf, and their
  relentless work for the Loxone community
- [JoDehli (PyLoxone, pyloxone-api)](https://github.com/JoDehli/PyLoxone): the
  WebSocket listener of the Python version was adapted from it
- [Alladdin](https://github.com/Alladdin): for his Loxone reference implementation
  and research
- [Node-Red-Contrib-Loxone](https://github.com/codmpm/node-red-contrib-loxone):
  for insights into handling the WebSocket communication
- [BetaWayOfLife](https://github.com/BetaWayOfLife): for PR #5 and #6 and the
  InfluxDB float migration script
- [Loxone](https://www.loxone.com/enen/kb/api/): for the openness to build upon
  their ecosystem

## Contributing

Contributions are welcome. Please open an issue first for major changes.

## License

MIT, see [LICENSE](LICENSE).
