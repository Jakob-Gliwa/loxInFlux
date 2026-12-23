//! The Loader's own logic on top of `LoxClient::config_xml`: when to download,
//! where the version comes from, and that HTTP never carries the password.
//! Selection (timestamp before version, since 0.4.1), download, LL refusals
//! and LoxCC/zip unpacking are covered by
//! loxwebsocket's own tests (`tests/miniserver_files.rs`, `config::loxcc`);
//! invalid UTF-8 in the XML by `controls`' unit tests.
#[path = "support/loxwebsocket/mod.rs"]
mod common;
use common::{FakeConfig, FakeMiniserver, RecordingHandler};
use loxinflux::{config::Config, miniserver::Loader};
use loxwebsocket::LoxClient;

const LIST: &str = "dev/fslist/prog/";
const FILE: &str = "dev/fsget/prog/sps_0272_20260727223721.LoxCC";
const APP: &str = "data/LoxAPP3.json";
const VERSION: &str = "2026-07-27 22:37:21";
const XML: &str =
    r#"<Root><C Type="Sensor" U="17a05a15-0243-d451-ffff68510c67e724" Title="Test"/></Root>"#;

fn fake_config(xml: &[u8]) -> FakeConfig {
    let mut cfg = FakeConfig::default();
    // A firmware 17 listing: the emergency configuration and an older zip
    // deployment beside the current bare LoxCC.
    cfg.files.insert(
        LIST.into(),
        b"Emergency.LoxCC\nsps_0252_20260430003125.zip\nsps_0272_20260727223721.LoxCC\nMusic.json"
            .to_vec(),
    );
    cfg.files.insert(FILE.into(), common::loxcc(xml));
    cfg.files.insert(
        APP.into(),
        format!(r#"{{"lastModified":"{VERSION}","controls":{{}}}}"#).into_bytes(),
    );
    cfg
}
async fn start(cfg: FakeConfig) -> (FakeMiniserver, LoxClient<RecordingHandler>, Config) {
    let fake = FakeMiniserver::start(cfg).await;
    // As the bridge does: the configuration needs a token with the Config right.
    let mut ws = common::test_config(&fake);
    ws.admin_access = true;
    let client = LoxClient::connect(ws, RecordingHandler::new().0)
        .await
        .unwrap();
    let mut config = Config::default();
    config.miniserver.host = "127.0.0.1".into();
    config.miniserver.port = fake.port();
    (fake, client, config)
}
fn gets(fake: &FakeMiniserver, path: &str) -> usize {
    fake.state.http_gets().iter().filter(|p| *p == path).count()
}

#[tokio::test]
async fn every_start_downloads_the_configuration_again() {
    let (fake, client, config) = start(fake_config(XML.as_bytes())).await;
    for _ in 0..2 {
        let controls = Loader::new(&config)
            .load_version(&client, Some(VERSION.into()))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(controls.grabber.len(), 1);
    }
    assert_eq!(gets(&fake, LIST), 2);
}

#[tokio::test]
async fn known_version_loads_once_and_skips_loxapp3() {
    let (fake, client, config) = start(fake_config(XML.as_bytes())).await;
    let mut loader = Loader::new(&config);
    let controls = loader.load_version(&client, Some(VERSION.into())).await;
    assert_eq!(controls.unwrap().unwrap().grabber.len(), 1);
    assert!(
        loader
            .load_version(&client, Some(VERSION.into()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!((gets(&fake, LIST), gets(&fake, FILE)), (1, 1));
    // Besides the handshake's credential-free probes, HTTP carries only the
    // token-authenticated download and the one-time keys it hashes with.
    let allowed = [
        LIST,
        FILE,
        "jdev/sys/getkey",
        "jdev/sys/getPublicKey",
        "jdev/cfg/apiKey",
        "jdev/cfg/api",
    ];
    for path in fake.state.http_gets() {
        assert!(
            allowed.contains(&path.as_str()),
            "unexpected HTTP request /{path}"
        );
    }
    assert_eq!(fake.state.count(APP), 0);
}

#[tokio::test]
async fn unknown_version_comes_from_loxapp3_over_the_websocket() {
    let (fake, client, config) = start(fake_config(XML.as_bytes())).await;
    let mut loader = Loader::new(&config);
    assert!(loader.load_version(&client, None).await.unwrap().is_some());
    assert_eq!(loader.version(), Some(VERSION));
    assert!(
        loader
            .load_version(&client, Some(VERSION.into()))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fake.state.count(APP), 1);
    assert_eq!(gets(&fake, APP), 0, "LoxAPP3.json must not go over HTTP");
    assert_eq!(gets(&fake, LIST), 1);
}
