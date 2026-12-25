# Vendored rumqttc 0.25.1

`src/`, `README.md` and `LICENSE` (Apache-2.0) come from
[rumqttc](https://github.com/bytebeamio/rumqtt) 0.25.1, the latest release.
It requires `rustls-webpki ^0.102.8`, which has open security advisories and
cannot be raised from outside the crate
([bytebeamio/rumqtt#1067](https://github.com/bytebeamio/rumqtt/issues/1067)).

Changes:

- `rustls-webpki` removed. Its only use was the `tls::Error::WebPki` variant.
- `rustls-pemfile` (unmaintained) removed. `src/tls.rs` reads PEM with
  `rustls-pki-types` instead.
- `Cargo.toml` declares only the `use-rustls-no-provider` feature; examples,
  tests and their dependencies are left out.

`src/tls.rs` is the only source file that differs.

Remove this directory, and `[patch.crates-io]` in the root `Cargo.toml`, once a
rumqttc release uses `rustls-webpki` 0.103.16 or later.
