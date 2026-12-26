# Changelog

## 0.7.2

### Fixed

- **MQTT output:** a batch could be counted as written and dropped although it
  never reached the broker: when the connection failed while it was being sent,
  or the broker stalled for more than five seconds. It is now sent again. The
  affected code is there since 0.5.0. QoS 0 still has no confirmation from the
  broker, so what the operating system accepted before a connection broke can
  still be lost.
- **MQTT output:** a batch above the broker's packet limit was dropped the same
  way (Mosquitto 2.1 accepts 2 MB by default, EMQX 1 MB; this takes a
  `batch_size` far above the default). Batches over 1 MB are now sent as several
  messages, split between points. With a broker limit below 1 MB, a refused
  batch is now retried instead of dropped: lower `batch_size`.

### Deprecated

- `processing.only_on_change` and `processing.heartbeat_interval` will be
  removed in a future version. With `only_on_change = true` loxInFlux now logs
  a warning with the Telegraf `dedup` configuration that replaces them. Both
  keep working until then. See "Writing only changes" in the README, also for
  what `dedup` does differently.

### Changed

- The configuration template no longer enables change-only writes, so a new
  installation writes every value unless Telegraf drops the unchanged ones;
  `config/telegraf.example.conf` does. Existing configurations behave as before.
- The MQTT client is now rumqttc-v4-next 0.35.0, a maintained fork of rumqttc.
  It confirms each publish once it has been flushed, which fixes the above, and
  uses the current `rustls-webpki`, so `cargo audit` no longer ignores any
  advisory. Protocol (MQTT 3.1.1, QoS 0) and configuration are unchanged.

## 0.7.1

### Changed

- rumqttc is the unmodified crate from crates.io again; the vendored copy of
  0.7.0 is gone. With it `rustls-webpki` 0.102.8 is back in the lockfile,
  because rumqttc 0.25.1 requires it
  ([bytebeamio/rumqtt#1067](https://github.com/bytebeamio/rumqtt/issues/1067)).
  `.cargo/audit.toml` lists its advisories (RUSTSEC-2026-0049, -0098, -0099,
  -0104, -0382) again. loxInFlux calls none of the affected code: rumqttc only
  names an error type of that crate, and certificates for MQTT and for the
  Miniserver are verified with the current `rustls-webpki` 0.103. No other
  behaviour changes.

## 0.7.0

Works with Miniserver firmware 17.3.12.11, and no known vulnerability is left in
the dependencies. **Breaking** if the Miniserver user has no right to Loxone
Config.

### Security

- `rustls-webpki` 0.102.8 is gone (RUSTSEC-2026-0049, -0098, -0099, -0104 and
  -0382). rumqttc, the MQTT client, requires it and has no release without it,
  so rumqttc 0.25.1 is now vendored without that dependency and without the
  unmaintained `rustls-pemfile` (see `vendor/rumqttc/PATCH.md`). loxInFlux did
  not verify certificates with the old crate; MQTT TLS used the current one
  before and still does.
- `cargo audit` runs without any ignored advisory.

### Fixed

- **Firmware 17.3.12.11 and later:** the Miniserver answered the
  configuration download with 403, so loxInFlux could not start. loxInFlux now
  asks for a token with the right to Loxone Config (loxwebsocket
  `admin_access`), which that firmware requires.

### Changed

- **The Miniserver user needs the right to Loxone Config** (an admin user). The
  documentation already asked for full access; a user without that right now
  stops at startup with an error naming the missing right, also on older
  firmware that used to serve the configuration without it.
- loxwebsocket 0.7.1: a throttled login (429) keeps its token instead of
  asking for a new one at once, refusals of the configuration download name
  the token's rights and the firmware version, the learned serial number is no
  longer logged at `info`, and the configuration is unpacked in safe Rust only
  (`lz4_flex` 1.0).
- quick-xml 0.43, tokio 1.55, rustix 1.1.7 and other locked dependencies.
  The builder image moved to Debian trixie (Rust 1.100.1).

## 0.6.0

The connection to the Miniserver is now verified TLS. **Breaking** for
Generation 1 and some other setups, see the
[README](README.md#breaking-changes-in-060). The data written to InfluxDB has
the same schema as 0.5.

### Security

- **TLS to the Miniserver is verified.** On port 443 loxInFlux used to accept
  any certificate (`tls_verify = false`, the default), so anyone in between
  could read and alter the session, and on port 80 (plain http) someone who
  could intercept the traffic could relay the login and obtain the
  full-access user's token. Now the default (`tls = "auto"`) always connects
  with TLS on port 443, whatever `port` says, and checks the Miniserver's public Loxone Cloud certificate: the chain against
  the Mozilla roots, the name against its serial number.
- The session token no longer crosses plain `ws://` readable (loxwebsocket
  0.5: `getjwt`/`refreshjwt` as `fenc`; 0.6.1: every spelling of a token
  command). A late answer to a timed-out grabber poll can no longer be handed
  to the next poll (0.6.1). Fragmented WebSocket messages are
  capped at 64 MiB, and the UUID maps use a randomly seeded hash.
- The Miniserver password no longer goes over HTTP. loxwebsocket 0.4 fetches
  the handshake's public key without credentials, and the configuration
  download (`dev/fslist`, `dev/fsget`) is authenticated with a one-time hash
  of the WebSocket session's token instead of Basic Auth. Before, every
  start, configuration change and WebSocket reconnect sent the full-access
  user's password, unencrypted on port 80.
- The version check at startup runs over the encrypted WebSocket too, and
  `LoxAPP3.json`, when needed for an unknown version, is fetched over the
  WebSocket instead of HTTP.

### Added

- `miniserver.tls`: `auto` (default), `loxonecloud`, `loxonecloud-offline`,
  `webpki`, `pinned` or `off`, with `miniserver.serial` and
  `miniserver.cert_sha256`. See README, "Miniserver TLS". `loxonecloud-offline`
  refuses to start without a serial or a known key, so a first contact cannot
  adopt another Miniserver's certificate.
- The serial and certificate key learned on the first connection, and a
  renewed key after a reconnect, are written into `config.toml`, editing only
  those two entries. A read-only file is not an error; the entries are logged
  for adding by hand.
- A refused Miniserver certificate is reported with its likely cause
  (expired, wrong serial, unknown issuer, wrong key).
- MQTT over TLS: `telegraf.mqtt.tls` and optional `telegraf.mqtt.ca_file`.
  Off by default, so existing configs are unchanged. Uses ring and the
  bundled Mozilla roots (no aws-lc-rs, no system store needed in the scratch
  image); `ca_file` replaces the public roots.

### Fixed

- The grabber's JSON repair fallback caps embedded-JSON probes at 64 per
  response, keeping crafted responses linear instead of quadratic.
- Measurement names and field keys drop trailing backslashes (a name of only
  backslashes becomes `_`). Before, such a name escaped the following
  separator and Telegraf rejected or mis-parsed the line. Tag values keep the
  legacy guard.

### Changed

- **Breaking: `auto` (the default) always connects with TLS on port 443** and
  ignores `miniserver.port`, with a warning when it is not 443. There is no
  fallback to http. A Generation 2 Miniserver on port 80 keeps working (over
  443 now); it gets a new token once, as the client identity is derived from
  the URL. To adapt:
  - Generation 1 (no TLS): `tls = "off"` with `port = 80` (or its port).
  - TLS on another port (port forwarding): `tls = "loxonecloud"` with that port.
  - A Miniserver kept offline whose certificate expired:
    `tls = "loxonecloud-offline"` with `serial`.
  - A certificate of your own: `pinned` or `webpki`.
  Insecure (any certificate on 443) is gone.
- `config/default_config.toml` now uses port 443 and `tls = "loxonecloud"`,
  and the documented Docker mount is writable (`:ro` dropped).
- `miniserver.tls_verify` is the old spelling of `tls = "webpki"`; it still
  works under `auto` and is refused next to another mode.
- loxwebsocket 0.6.1 (with feature `config`). The configuration comes from
  `LoxClient::config_xml`: selecting the newest file in `/prog`, the
  token-authenticated download and LoxCC/zip unpacking all live in
  loxwebsocket now, sharing the WebSocket's TLS settings. Its timeouts apply
  (30 s for the listing, 120 s for the file) instead of
  `miniserver.request_timeout`. reqwest is gone, and `--healthcheck` probes
  the monitoring endpoint over plain TCP. One TLS stack (rustls with ring)
  remains; `zip`, `lz4_flex`, `crc32fast` and the own download code are no
  longer part of loxInFlux.
- Startup order: the WebSocket connects before the configuration is
  downloaded, because the download authenticates with its token. The initial
  snapshot waits in the input queue (`telegraf.queue_capacity`, default
  65536) until the routes are known; an overflow stops loxInFlux with an
  error, as before.
- Redirects from the Miniserver are no longer followed; a redirect is
  reported as an error naming its target.
- The client UUID sent to the Miniserver is derived from URL and user and no
  longer changes with each release; the token list still shows the version.
- The newest configuration in `/prog` is chosen by loxwebsocket, by timestamp
  first as before (loxwebsocket 0.4.1), so a project restored from an older
  file still wins over a newer-numbered stale deployment.
- The Docker image no longer ships `/etc/ssl/certs/ca-certificates.crt`.
  Nothing reads the system trust store: TLS to the Miniserver and MQTT uses
  the compiled-in Mozilla roots or `telegraf.mqtt.ca_file`.
- quick-xml 0.42 (str-based API). Parse output is byte-identical on three real
  exports; parse time +2–4 % (quick-xml now validates UTF-8 per event),
  allocations unchanged.
- Rust 1.100 (toolchain 1.100.1 in CI, release and Docker).
- Tests no longer depend on `rand`; the fake Miniserver derives salts from
  std's randomly seeded hasher.
- rsa 0.10 throughout (loxwebsocket 0.4 and the test fake); the
  RUSTSEC-2023-0071 audit exception is gone. The test fake Miniserver follows
  loxwebsocket 0.6.1's, including token-authenticated HTTP and `fenc`.
- Semver-compatible dependency updates (`cargo update`).

## 0.5.0

Rust rewrite of loxInFlux. **Breaking:** the data written to InfluxDB changes.
Details in the [README](README.md#breaking-changes-in-050).

### Breaking changes

- Every number is written as a float (`42.0`, never `42i`). Fields that 0.3
  stored as integers or strings reject the new values with
  `field type conflict` in the same InfluxDB shard.
- Numbers with units (`523ppm`, `19.8°`, `-331 W`) are written as floats.
- Text goes into its own field `__text__<field>`; empty values and Loxone
  placeholders such as `<v.i>` are dropped and counted.
- The image is a single static binary `FROM scratch`: no Python, no shell, no
  `docker-entrypoint.sh`.
- Nothing is stored on disk: the Miniserver configuration stays in memory, the
  `/app/data` mount and `[paths]` are no longer used.
- `telegraf.round_floats` and `telegraf.round_decimals` log a deprecation
  warning.

### Migrating the history

Existing buckets written by 0.3 need their history moved to the new schema
before 0.5 writes into them.
[loxInFlux-migration-helper](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper)
does this: it copies the bucket with the same conversions as 0.5, verifies it,
catches up and swaps the bucket names. Follow its
[switchover guide](https://github.com/Jakob-Gliwa/loxInFlux-migration-helper/blob/main/docs/switchover.md).
Alternatives (fresh bucket, in-place script) are in
[docs/migration.md](docs/migration.md#upgrading-from-03-to-05). If you are not
ready, pin `acidcliff/loxinflux:0.3`.

### New

- Health and metrics endpoint on port 9108 (`/health`, `/metrics`) with a
  Docker healthcheck.
- `--check-config` validates a configuration without starting.
- `[processing]` options for unit parsing, empty values, placeholders and
  separate text fields.
- The configuration version is checked over the encrypted WebSocket session
  instead of HTTP with Basic auth.
- Configurable rate limit for polling commands (`general.grabber_rate_limit`);
  firmware 17.3 blocks clients that send commands in a burst.
- Logs show the cause, the target and the recovery of failures.

## 0.3.0

Miniserver firmware 17 support, configuration download over HTTP instead of
FTP, test suite and release gates. See the
[release notes](https://github.com/Jakob-Gliwa/loxInFlux/releases/tag/v0.3.0).
