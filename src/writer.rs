use crate::{
    config::{Protocol, Telegraf},
    metrics::{self, Metrics},
    pipeline::Batch,
};
use anyhow::{Context, Result, bail, ensure};
use bytes::Bytes;
use rumqttc::{AsyncClient, Event, Incoming, MqttOptions, Outgoing, PublishOptions};
use std::{
    ops::Range,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};
use tokio::{
    io::AsyncWriteExt,
    net::{TcpStream, UdpSocket},
    task::JoinHandle,
    time::{error::Elapsed, sleep, timeout},
};

/// Largest MQTT message. A longer batch is split between points to stay within
/// the packet limit brokers ship with (Mosquitto 2 MB, EMQX 1 MB). A broker
/// disconnects on a larger one, so sending it again would never succeed.
const MQTT_MESSAGE_BYTES: usize = 1_000_000;

/// Splits line protocol between points into pieces of at most `max` bytes. A
/// longer point is a piece of its own.
fn pieces(data: &str, max: usize) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut start = 0;
    std::iter::from_fn(move || {
        let rest = &data.as_bytes()[start..];
        if rest.is_empty() {
            return None;
        }
        let len = if rest.len() <= max {
            rest.len()
        } else {
            // After the last point that fits, else after the one that does not.
            rest[..max]
                .iter()
                .rposition(|&b| b == b'\n')
                .or_else(|| rest.iter().position(|&b| b == b'\n'))
                .map_or(rest.len(), |i| i + 1)
        };
        let piece = start..start + len;
        start += len;
        Some(piece)
    })
}

enum Transport {
    Udp(UdpSocket),
    Tcp(TcpStream),
    Execd(crate::stdout::Output),
    Mqtt(MqttTransport),
}
struct MqttTransport {
    client: AsyncClient,
    task: JoinHandle<Result<()>>,
    topic: String,
}
impl Drop for MqttTransport {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Writer {
    config: Telegraf,
    metrics: Arc<Metrics>,
    transport: Option<Transport>,
    /// Where points go, without credentials; only formatted into logs.
    output: String,
    announced: bool,
}

fn output_name(config: &Telegraf) -> String {
    let address = |host: &str, port: u16| {
        if host.contains(':') && !host.starts_with('[') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }
    };
    match config.protocol {
        Protocol::Udp => format!("udp://{}", address(&config.host, config.port)),
        Protocol::Tcp => format!("tcp://{}", address(&config.host, config.port)),
        Protocol::Mqtt => format!(
            "mqtt://{}/{}",
            address(&config.mqtt.host, config.mqtt.port),
            config.mqtt.topic
        ),
        Protocol::Execd => "execd stdout".into(),
    }
}

/// The full error chain, or which deadline expired.
fn describe(result: &std::result::Result<Result<()>, Elapsed>, limit_secs: u64) -> String {
    match result {
        Ok(Ok(())) => "ok".into(),
        Ok(Err(error)) => format!("{error:#}"),
        Err(_) => format!("timed out after {limit_secs} s"),
    }
}

impl Writer {
    pub fn new(config: Telegraf, metrics: Arc<Metrics>) -> Self {
        Self {
            output: output_name(&config),
            config,
            metrics,
            transport: None,
            announced: false,
        }
    }
    async fn connect(&mut self) -> Result<()> {
        self.transport = Some(match self.config.protocol {
            Protocol::Udp => {
                let remote = tokio::net::lookup_host((self.config.host.as_str(), self.config.port))
                    .await?
                    .next()
                    .context("No Telegraf address")?;
                let socket = UdpSocket::bind(if remote.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                })
                .await?;
                socket.connect(remote).await?;
                Transport::Udp(socket)
            }
            Protocol::Tcp => {
                let socket =
                    TcpStream::connect((self.config.host.as_str(), self.config.port)).await?;
                socket.set_nodelay(true)?;
                Transport::Tcp(socket)
            }
            Protocol::Execd => Transport::Execd(crate::stdout::Output::open()?),
            Protocol::Mqtt => {
                let cfg = &self.config.mqtt;
                let mut options = MqttOptions::new(&cfg.client_id, (cfg.host.as_str(), cfg.port));
                options.set_keep_alive(60);
                options.set_max_packet_size(64 * 1024, 16 * 1024 * 1024);
                if let Some(user) = cfg.username.as_ref().filter(|user| !user.is_empty()) {
                    options.set_credentials(user, cfg.password.clone().unwrap_or_default());
                }
                if cfg.tls {
                    options.set_transport(rumqttc::Transport::tls_with_config(
                        rumqttc::TlsConfiguration::Rustls(mqtt_tls(cfg)?),
                    ));
                }
                let (client, mut eventloop) = AsyncClient::builder(options).capacity(32).build();
                // Establish the initial session synchronously; a queue accepting
                // publishes is not proof of a healthy broker connection.
                loop {
                    if matches!(
                        eventloop.poll().await?,
                        Event::Incoming(Incoming::ConnAck(_))
                    ) {
                        break;
                    }
                }
                let metrics = self.metrics.clone();
                let max = self.config.max_retries;
                let output = self.output.clone();
                let task = tokio::spawn(async move {
                    let mut failures = 0u32;
                    let mut first_failure = None::<Instant>;
                    loop {
                        match eventloop.poll().await {
                            Ok(Event::Incoming(Incoming::ConnAck(_))) => {
                                if let Some(first) = first_failure.take() {
                                    tracing::info!(
                                        output = %output,
                                        failed_attempts = failures,
                                        outage_s = %format_args!("{:.1}", first.elapsed().as_secs_f64()),
                                        "MQTT connection restored"
                                    );
                                }
                                failures = 0;
                                metrics.output_ready.store(true, Ordering::Relaxed);
                            }
                            Ok(Event::Outgoing(Outgoing::Disconnect)) => return Ok(()),
                            Ok(_) => {}
                            Err(error) => {
                                metrics.output_ready.store(false, Ordering::Relaxed);
                                metrics::inc(&metrics.write_errors);
                                failures = failures.saturating_add(1);
                                first_failure.get_or_insert_with(Instant::now);
                                if max > 0 && failures >= max as u32 {
                                    return Err(anyhow::Error::from(error).context(format!(
                                        "MQTT connection to {output} failed after {failures} attempts"
                                    )));
                                }
                                tracing::warn!(
                                    output = %output,
                                    attempt = failures,
                                    error = %error,
                                    "MQTT connection failed; retrying"
                                );
                                sleep(Duration::from_secs(1u64 << failures.min(5))).await;
                            }
                        }
                    }
                });
                Transport::Mqtt(MqttTransport {
                    client,
                    task,
                    topic: cfg.topic.clone(),
                })
            }
        });
        self.metrics.output_ready.store(true, Ordering::Relaxed);
        Ok(())
    }
    pub async fn initialize(&mut self) -> Result<()> {
        let mut failures = 0;
        loop {
            let result = timeout(
                Duration::from_secs(self.config.write_timeout),
                self.connect(),
            )
            .await;
            if matches!(result, Ok(Ok(()))) {
                // Reconnects after a failed write are reported once the batch
                // is delivered, see write_data.
                if !self.announced {
                    self.announced = true;
                    tracing::info!(
                        output = %self.output,
                        failed_attempts = failures,
                        "Output connected"
                    );
                }
                return Ok(());
            }
            self.metrics.output_ready.store(false, Ordering::Relaxed);
            metrics::inc(&self.metrics.write_errors);
            failures += 1;
            let error = describe(&result, self.config.write_timeout);
            if self.config.max_retries > 0 && failures >= self.config.max_retries {
                bail!(
                    "Output connection to {} failed after {failures} attempts: {error}",
                    self.output
                );
            }
            tracing::warn!(
                output = %self.output,
                attempt = failures,
                error = %error,
                "Output connection failed; retrying"
            );
            sleep(Duration::from_secs(1)).await;
        }
    }
    pub async fn write(&mut self, batch: &mut Batch) -> Result<()> {
        if self.config.protocol == Protocol::Mqtt && batch.points > 0 {
            // Transfer the existing allocation to the MQTT queue. Retain one
            // handle across retries, then reclaim the buffer when it is unique.
            let payload = Bytes::from(std::mem::take(&mut batch.data));
            // SAFETY: payload was just moved from a String. Bytes and all
            // published clones are immutable throughout this operation.
            let data = unsafe { std::str::from_utf8_unchecked(&payload) };
            let result = self
                .write_data(data, batch.points, batch.fields, Some(&payload))
                .await;
            // SAFETY: publishing never mutates our Bytes handle. Conversion
            // to Vec preserves the validated String's exact byte sequence.
            batch.data = unsafe { String::from_utf8_unchecked(payload.into()) };
            result
        } else {
            self.write_data(&batch.data, batch.points, batch.fields, None)
                .await
        }
    }
    async fn write_data(
        &mut self,
        data: &str,
        points: u64,
        fields: u64,
        mqtt_payload: Option<&Bytes>,
    ) -> Result<()> {
        if points == 0 {
            return Ok(());
        }
        if self.config.protocol == Protocol::Udp {
            ensure!(
                data.split_inclusive('\n')
                    .all(|s| s.len() <= self.config.udp_max_bytes),
                "A point exceeds telegraf.udp_max_bytes; increase the limit or use TCP/MQTT/execd"
            );
        }
        let mut failures = 0;
        let mut first_failure = None::<Instant>;
        loop {
            if self.transport.is_none() {
                self.initialize().await?;
            }
            let result = timeout(
                Duration::from_secs(self.config.write_timeout),
                send(
                    self.transport.as_mut().unwrap(),
                    data,
                    self.config.udp_max_bytes,
                    mqtt_payload,
                ),
            )
            .await;
            match result {
                Ok(Ok(())) => {
                    metrics::add(&self.metrics.points_written, points);
                    metrics::add(&self.metrics.values_written, fields);
                    metrics::add(&self.metrics.bytes_written, data.len() as u64);
                    self.metrics
                        .last_written_ns
                        .store(metrics::timestamp_ns(), Ordering::Relaxed);
                    if let Some(first) = first_failure {
                        tracing::info!(
                            output = %self.output,
                            failed_attempts = failures,
                            outage_s = %format_args!("{:.1}", first.elapsed().as_secs_f64()),
                            "Output recovered"
                        );
                    }
                    return Ok(());
                }
                other => {
                    self.metrics.output_ready.store(false, Ordering::Relaxed);
                    metrics::inc(&self.metrics.write_errors);
                    // Keep this exact batch for retry, including timestamps. A
                    // TCP disconnect may have delivered a prefix already.
                    self.transport = None;
                    failures += 1;
                    first_failure.get_or_insert_with(Instant::now);
                    let error = describe(&other, self.config.write_timeout);
                    if self.config.max_retries > 0 && failures >= self.config.max_retries {
                        bail!(
                            "Output write to {} failed after {failures} attempts: {error}",
                            self.output
                        );
                    }
                    tracing::warn!(
                        output = %self.output,
                        attempt = failures,
                        error = %error,
                        "Output write failed; retaining batch and retrying"
                    );
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
    pub async fn close(&mut self) -> Result<()> {
        // Even a failed shutdown consumes the transport and makes readiness
        // false. A second close must not reuse a stopped MQTT worker/socket.
        self.metrics.output_ready.store(false, Ordering::Relaxed);
        match self.transport.take().as_mut() {
            Some(Transport::Tcp(t)) => t.shutdown().await?,
            Some(Transport::Execd(t)) => t.flush().await?,
            Some(Transport::Mqtt(t)) => {
                t.client.disconnect().await?;
                (&mut t.task).await??;
            }
            _ => {}
        }
        Ok(())
    }
    pub async fn wait_failure(&mut self) -> Result<()> {
        match self.transport.as_mut() {
            Some(Transport::Mqtt(t)) => {
                let result = (&mut t.task).await;
                self.metrics.output_ready.store(false, Ordering::Relaxed);
                result.context("MQTT worker panicked")??;
                bail!("MQTT worker exited unexpectedly")
            }
            _ => std::future::pending().await,
        }
    }
}
async fn send(
    transport: &mut Transport,
    data: &str,
    udp_max: usize,
    mqtt_payload: Option<&Bytes>,
) -> Result<()> {
    match transport {
        Transport::Udp(socket) => {
            for piece in pieces(data, udp_max) {
                let n = socket.send(&data.as_bytes()[piece.clone()]).await?;
                ensure!(n == piece.len(), "Partial UDP datagram");
            }
        }
        Transport::Tcp(stream) => stream.write_all(data.as_bytes()).await?,
        Transport::Execd(stdout) => {
            stdout.write_all(data.as_bytes()).await?;
            stdout.flush().await?;
        }
        Transport::Mqtt(t) => {
            ensure!(!t.task.is_finished(), "MQTT worker stopped");
            let payload = mqtt_payload.expect("MQTT payload ownership");
            for piece in pieces(data, MQTT_MESSAGE_BYTES) {
                ensure!(
                    piece.len() + t.topic.len() + 16 < 16 * 1024 * 1024,
                    "MQTT point exceeds 16 MiB"
                );
                // The notice resolves once this packet is flushed, and with an
                // error if that failed. Merely enqueuing is not a write.
                t.client
                    .publish_tracked(
                        t.topic.as_str(),
                        payload.slice(piece),
                        PublishOptions::at_most_once(),
                    )
                    .await
                    .context("MQTT worker stopped")?
                    .wait_async()
                    .await
                    .context("MQTT publish was not sent")?;
            }
        }
    }
    Ok(())
}

/// rustls client configuration for MQTT over TLS. Uses ring explicitly (no
/// process-wide provider, no aws-lc-rs). Without `ca_file` the broker must
/// present a certificate from the public Mozilla roots; with it, only that CA
/// is trusted. Hostname or IP must match the certificate.
fn mqtt_tls(cfg: &crate::config::Mqtt) -> Result<std::sync::Arc<rustls::ClientConfig>> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let roots = match &cfg.ca_file {
        None => rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        },
        Some(path) => {
            let pem = std::fs::read(path)
                .with_context(|| format!("Reading telegraf.mqtt.ca_file {}", path.display()))?;
            let mut roots = rustls::RootCertStore::empty();
            for cert in CertificateDer::pem_slice_iter(&pem) {
                roots
                    .add(cert.with_context(|| format!("Invalid PEM in {}", path.display()))?)
                    .with_context(|| format!("Invalid CA certificate in {}", path.display()))?;
            }
            anyhow::ensure!(
                !roots.is_empty(),
                "telegraf.mqtt.ca_file {} contains no certificate",
                path.display()
            );
            roots
        }
    };
    // rustls deprecates ring's provider only for lacking post-quantum key
    // exchange; aws-lc-rs was ruled out deliberately and loxwebsocket uses the
    // same provider. There is no non-deprecated ring constructor.
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    Ok(std::sync::Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt;
    async fn packet(socket: &mut (impl tokio::io::AsyncRead + Unpin)) -> (u8, Vec<u8>) {
        let kind = socket.read_u8().await.unwrap();
        let mut size = 0;
        let mut scale = 1;
        loop {
            let b = socket.read_u8().await.unwrap();
            size += (b & 127) as usize * scale;
            if b & 128 == 0 {
                break;
            }
            scale *= 128;
        }
        let mut body = vec![0; size];
        socket.read_exact(&mut body).await.unwrap();
        (kind, body)
    }
    #[test]
    fn output_names_identify_the_target_without_credentials() {
        let mut cfg = Telegraf {
            host: "telegraf".into(),
            port: 8094,
            ..Default::default()
        };
        assert_eq!(output_name(&cfg), "udp://telegraf:8094");
        cfg.protocol = Protocol::Tcp;
        cfg.host = "fd00::1".into();
        assert_eq!(output_name(&cfg), "tcp://[fd00::1]:8094");
        cfg.protocol = Protocol::Mqtt;
        cfg.mqtt.host = "broker".into();
        cfg.mqtt.username = Some("user".into());
        cfg.mqtt.password = Some("secret".into());
        let name = output_name(&cfg);
        assert_eq!(name, format!("mqtt://broker:1883/{}", cfg.mqtt.topic));
        assert!(!name.contains("user") && !name.contains("secret"));
        cfg.protocol = Protocol::Execd;
        assert_eq!(output_name(&cfg), "execd stdout");
    }
    #[tokio::test]
    async fn describe_shows_the_error_chain_or_the_deadline() {
        let refused = Err(anyhow::anyhow!("Connection refused").context("Write to telegraf:8094"));
        assert_eq!(
            describe(&Ok(refused), 5),
            "Write to telegraf:8094: Connection refused"
        );
        assert_eq!(describe(&Ok(Ok(())), 5), "ok");
        let elapsed = timeout(Duration::ZERO, std::future::pending::<Result<()>>()).await;
        assert_eq!(describe(&elapsed, 5), "timed out after 5 s");
    }
    #[tokio::test]
    async fn mqtt_flushes_large_batch_before_reporting_written_and_disconnects() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let line = "measurement,room=Küche value=\"Grüße 🌡️\" 42\n";
        let expected = line.repeat(1000);
        let broker_expected = expected.clone();
        let broker = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let (kind, _) = packet(&mut socket).await;
            assert_eq!(kind, 0x10);
            socket.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            let (kind, body) = packet(&mut socket).await;
            assert_eq!(kind, 0x30);
            let topic_size = u16::from_be_bytes([body[0], body[1]]) as usize;
            assert_eq!(&body[2..2 + topic_size], b"loxone/metrics");
            assert_eq!(&body[2 + topic_size..], broker_expected.as_bytes());
            let (kind, _) = packet(&mut socket).await;
            assert_eq!(kind, 0xe0);
        });
        let mut cfg = Telegraf {
            protocol: Protocol::Mqtt,
            max_retries: 1,
            ..Default::default()
        };
        cfg.mqtt.host = "127.0.0.1".into();
        cfg.mqtt.port = port;
        let m = Arc::new(Metrics::default());
        let mut writer = Writer::new(cfg, m.clone());
        timeout(Duration::from_secs(5), async {
            writer.initialize().await.unwrap();
            let mut batch = Batch {
                data: expected.clone(),
                points: 1000,
                fields: 1000,
            };
            writer.write(&mut batch).await.unwrap();
            assert_eq!(
                batch.data, expected,
                "MQTT must restore the exact UTF-8 batch"
            );
            assert_eq!(metrics::read(&m.points_written), 1000);
            writer.close().await.unwrap();
            broker.await.unwrap();
        })
        .await
        .unwrap();
    }
    const TLS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/mqtt_tls");
    /// One-connection TLS broker on 127.0.0.1: CONNECT -> CONNACK, then hands
    /// back the first PUBLISH body. Certificate signed by the fixture CA.
    async fn tls_broker() -> (u16, tokio::task::JoinHandle<Option<Vec<u8>>>) {
        use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
        let certs = CertificateDer::pem_file_iter(format!("{TLS_DIR}/server.pem"))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let key = PrivateKeyDer::from_pem_file(format!("{TLS_DIR}/server.key")).unwrap();
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let broker = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            // A client that rejects the certificate aborts the handshake.
            let mut tls = acceptor.accept(socket).await.ok()?;
            assert_eq!(packet(&mut tls).await.0, 0x10);
            tls.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            let (kind, body) = packet(&mut tls).await;
            assert_eq!(kind, 0x30);
            Some(body)
        });
        (port, broker)
    }
    fn tls_telegraf(port: u16, ca_file: Option<&str>) -> Telegraf {
        let mut cfg = Telegraf {
            protocol: Protocol::Mqtt,
            max_retries: 1,
            ..Default::default()
        };
        cfg.mqtt.host = "127.0.0.1".into();
        cfg.mqtt.port = port;
        cfg.mqtt.tls = true;
        cfg.mqtt.ca_file = ca_file.map(|name| format!("{TLS_DIR}/{name}").into());
        cfg
    }
    #[tokio::test]
    async fn mqtt_tls_publishes_through_a_broker_signed_by_ca_file() {
        let (port, broker) = tls_broker().await;
        let mut writer = Writer::new(
            tls_telegraf(port, Some("ca.pem")),
            Arc::new(Metrics::default()),
        );
        timeout(Duration::from_secs(5), async {
            writer.initialize().await.unwrap();
            let mut batch = Batch {
                data: "m value=1 42\n".into(),
                points: 1,
                fields: 1,
            };
            writer.write(&mut batch).await.unwrap();
            let body = broker.await.unwrap().expect("TLS handshake");
            let topic = u16::from_be_bytes([body[0], body[1]]) as usize;
            assert_eq!(&body[2 + topic..], b"m value=1 42\n");
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn mqtt_tls_rejects_a_broker_outside_the_trusted_roots() {
        // Public Mozilla roots do not contain the fixture CA, and a CA file
        // that is not the issuer must not be trusted either.
        for ca_file in [None, Some("server.pem")] {
            let (port, broker) = tls_broker().await;
            let mut writer = Writer::new(tls_telegraf(port, ca_file), Arc::new(Metrics::default()));
            let result = timeout(Duration::from_secs(5), writer.initialize())
                .await
                .unwrap();
            assert!(result.is_err(), "{ca_file:?} must not be trusted");
            assert!(
                broker.await.unwrap().is_none(),
                "no MQTT data over a rejected TLS session"
            );
        }
    }
    #[test]
    fn mqtt_tls_ca_file_errors_name_the_file() {
        let mut cfg = crate::config::Mqtt {
            tls: true,
            ..Default::default()
        };
        for (name, needle) in [("missing.pem", "Reading"), ("server.key", "no certificate")] {
            cfg.ca_file = Some(format!("{TLS_DIR}/{name}").into());
            let error = format!("{:#}", mqtt_tls(&cfg).unwrap_err());
            assert!(error.contains(needle) && error.contains(name), "{error}");
        }
        cfg.ca_file = Some(format!("{TLS_DIR}/ca.pem").into());
        assert!(mqtt_tls(&cfg).is_ok());
    }
    #[tokio::test]
    async fn failed_mqtt_close_consumes_transport_and_can_be_repeated() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (drop_tx, drop_rx) = tokio::sync::oneshot::channel();
        let broker = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(packet(&mut socket).await.0, 0x10);
            socket.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            drop_rx.await.unwrap();
        });
        let mut cfg = Telegraf {
            protocol: Protocol::Mqtt,
            max_retries: 1,
            ..Default::default()
        };
        cfg.mqtt.host = "127.0.0.1".into();
        cfg.mqtt.port = port;
        let m = Arc::new(Metrics::default());
        let mut writer = Writer::new(cfg, m.clone());
        timeout(Duration::from_secs(3), async {
            writer.initialize().await.unwrap();
            drop_tx.send(()).unwrap();
            broker.await.unwrap();
            while m.output_ready.load(Ordering::Relaxed) {
                tokio::task::yield_now().await;
            }
            assert!(writer.close().await.is_err());
            assert!(writer.transport.is_none());
            assert!(!m.output_ready.load(Ordering::Relaxed));
            writer.close().await.unwrap();
        })
        .await
        .unwrap();
    }
    #[tokio::test]
    async fn udp_batches_without_splitting_lines() {
        let listener = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let cfg = Telegraf {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            udp_max_bytes: 512,
            ..Default::default()
        };
        let m = Arc::new(Metrics::default());
        let mut writer = Writer::new(cfg, m.clone());
        writer.initialize().await.unwrap();
        let line = format!("m,name={} f=21.2 42\n", "x".repeat(200));
        let mut batch = Batch {
            data: line.repeat(3),
            points: 3,
            fields: 3,
        };
        writer.write(&mut batch).await.unwrap();
        let mut buf = [0; 2048];
        let n = listener.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], line.repeat(2).as_bytes());
        let n = listener.recv(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], line.as_bytes());
        assert_eq!(metrics::read(&m.points_written), 3);
    }
    #[tokio::test]
    async fn tcp_frames_are_newline_terminated_and_flushed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = Telegraf {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
            protocol: Protocol::Tcp,
            max_retries: 1,
            ..Default::default()
        };
        let mut writer = Writer::new(cfg, Arc::new(Metrics::default()));
        writer.initialize().await.unwrap();
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut batch = Batch {
            data: "m f=1.0 1\nm f=2.0 2\n".into(),
            points: 2,
            fields: 2,
        };
        writer.write(&mut batch).await.unwrap();
        let mut actual = vec![0; batch.data.len()];
        socket.read_exact(&mut actual).await.unwrap();
        assert_eq!(actual, batch.data.as_bytes());
    }
    #[tokio::test]
    async fn oversize_udp_is_an_error_not_a_silent_loss() {
        let cfg = Telegraf {
            udp_max_bytes: 512,
            ..Default::default()
        };
        let mut writer = Writer::new(cfg, Arc::new(Metrics::default()));
        assert!(
            writer
                .write(&mut Batch {
                    data: "x".repeat(600),
                    points: 1,
                    fields: 1
                })
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn tcp_retry_limit_is_exact_and_failure_reaches_caller() {
        let metrics = Arc::new(Metrics::default());
        let mut writer = Writer::new(
            Telegraf {
                host: "127.0.0.1".into(),
                port: 0,
                protocol: Protocol::Tcp,
                max_retries: 2,
                write_timeout: 1,
                ..Default::default()
            },
            metrics.clone(),
        );
        let result = timeout(Duration::from_secs(4), writer.initialize())
            .await
            .unwrap();
        assert!(result.is_err());
        assert_eq!(metrics::read(&metrics.write_errors), 2);
        assert!(!metrics.output_ready.load(Ordering::Relaxed));
    }
    #[tokio::test]
    async fn mqtt_empty_username_is_anonymous_and_nonempty_credentials_are_preserved() {
        for user in ["", "mqttuser"] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let broker = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let (kind, body) = packet(&mut socket).await;
                assert_eq!(kind, 0x10);
                assert_eq!(body[7] & 0xc0, if user.is_empty() { 0 } else { 0xc0 });
                let client_len = u16::from_be_bytes([body[10], body[11]]) as usize;
                let credentials = &body[12 + client_len..];
                if user.is_empty() {
                    assert!(credentials.is_empty());
                } else {
                    assert_eq!(credentials, b"\x00\x08mqttuser\x00\x06secret");
                }
                socket.write_all(&[0x20, 2, 0, 0]).await.unwrap();
                assert_eq!(packet(&mut socket).await.0, 0xe0);
            });
            let mut cfg = Telegraf {
                protocol: Protocol::Mqtt,
                max_retries: 1,
                ..Default::default()
            };
            cfg.mqtt.host = "127.0.0.1".into();
            cfg.mqtt.port = port;
            cfg.mqtt.username = Some(user.into());
            cfg.mqtt.password = Some("secret".into());
            timeout(Duration::from_secs(5), async {
                let mut writer = Writer::new(cfg, Arc::new(Metrics::default()));
                writer.initialize().await.unwrap();
                writer.close().await.unwrap();
                broker.await.unwrap();
            })
            .await
            .unwrap();
        }
    }
    #[tokio::test]
    async fn tcp_nonpositive_retry_limits_retry_until_server_recovers() {
        for max_retries in [0, -1] {
            let reservation = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = reservation.local_addr().unwrap();
            drop(reservation);
            let metrics = Arc::new(Metrics::default());
            let mut writer = Writer::new(
                Telegraf {
                    host: "127.0.0.1".into(),
                    port: addr.port(),
                    protocol: Protocol::Tcp,
                    max_retries,
                    write_timeout: 1,
                    ..Default::default()
                },
                metrics.clone(),
            );
            let task = tokio::spawn(async move {
                writer.initialize().await?;
                Ok::<_, anyhow::Error>(writer)
            });
            timeout(Duration::from_secs(3), async {
                while metrics::read(&metrics.write_errors) == 0 {
                    sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert!(!metrics.output_ready.load(Ordering::Relaxed));
            let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
            let mut writer = timeout(Duration::from_secs(3), task)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert!(metrics.output_ready.load(Ordering::Relaxed));
            writer.close().await.unwrap();
            drop(listener);
        }
    }

    #[test]
    fn pieces_split_between_points() {
        let cut = |data: &'static str, max| pieces(data, max).map(|p| &data[p]).collect::<Vec<_>>();
        assert_eq!(cut("aa\nbb\ncc\n", 6), ["aa\nbb\n", "cc\n"]);
        assert_eq!(cut("aa\nbb\ncc\n", 100), ["aa\nbb\ncc\n"]);
        assert_eq!(cut("aaaaaaaa\nb\n", 4), ["aaaaaaaa\n", "b\n"]);
        assert_eq!(cut("", 4), [""; 0]);
    }

    #[tokio::test]
    async fn mqtt_splits_a_large_batch_between_points() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let data = format!("m f=\"{}\" 1\n", "x".repeat(1000)).repeat(2500);
        let size = data.len();
        let broker = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            connack(&mut socket).await;
            let mut messages = Vec::new();
            let mut received = String::new();
            while received.len() < size {
                let body = packet(&mut socket).await.1;
                let topic = 2 + usize::from(u16::from_be_bytes([body[0], body[1]]));
                messages.push(body.len() - topic);
                received.push_str(std::str::from_utf8(&body[topic..]).unwrap());
            }
            (messages, received)
        });
        let mut cfg = Telegraf {
            protocol: Protocol::Mqtt,
            ..Default::default()
        };
        cfg.mqtt.host = "127.0.0.1".into();
        cfg.mqtt.port = port;
        let metrics: Arc<Metrics> = Arc::default();
        let mut writer = Writer::new(cfg, metrics.clone());
        let mut batch = Batch {
            data: data.clone(),
            points: 2500,
            fields: 2500,
        };
        writer.write(&mut batch).await.unwrap();
        let (messages, received) = broker.await.unwrap();
        assert_eq!(messages.len(), 3);
        assert!(messages.iter().all(|&len| len <= MQTT_MESSAGE_BYTES));
        assert!(received == data, "points changed or out of order");
        assert_eq!(batch.data, data);
        assert_eq!(metrics.points_written.load(Ordering::Relaxed), 2500);
    }

    async fn connack(socket: &mut tokio::net::TcpStream) {
        assert_eq!(packet(socket).await.0, 0x10);
        socket.write_all(&[0x20, 2, 0, 0]).await.unwrap();
    }

    /// Writes one batch, too large for the socket buffers, to a broker whose
    /// first connection fails: it hangs (`stall`) or is cut mid-write. The batch
    /// counts as written only once it has arrived on the next connection.
    async fn delivered_after_a_failed_connection(stall: bool) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (received, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let broker = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            connack(&mut first).await;
            if !stall {
                first.read_exact(&mut vec![0; 64 * 1024]).await.unwrap();
                // Unread data is left behind, so the client's write fails.
                drop(first);
            }
            let (mut second, _) = listener.accept().await.unwrap();
            connack(&mut second).await;
            received.send(packet(&mut second).await.1.len()).unwrap();
            std::future::pending::<()>().await;
        });
        let mut cfg = Telegraf {
            protocol: Protocol::Mqtt,
            ..Default::default()
        };
        cfg.mqtt.host = "127.0.0.1".into();
        cfg.mqtt.port = port;
        let metrics: Arc<Metrics> = Arc::default();
        let mut writer = Writer::new(cfg, metrics.clone());
        let data = format!("m f=\"{}\" 1\n", "x".repeat(12 << 20));
        let size = data.len();
        let mut batch = Batch {
            data,
            points: 1,
            fields: 1,
        };
        timeout(Duration::from_secs(30), writer.write(&mut batch))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(metrics.points_written.load(Ordering::Relaxed), 1);
        let body = timeout(Duration::from_secs(5), arrived.recv())
            .await
            .expect("counted as written but never arrived");
        assert!(body.unwrap() > size);
        broker.abort();
    }

    #[tokio::test]
    async fn mqtt_resends_a_batch_cut_off_mid_write() {
        delivered_after_a_failed_connection(false).await;
    }

    #[tokio::test]
    async fn mqtt_resends_a_batch_to_a_stalled_broker() {
        delivered_after_a_failed_connection(true).await;
    }
}
