# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.3.0] - 2026-12-10

### Changed

- BREAKING: Use `aws-lc-rs` instead of `ring` as the rustls crypto provider. rustls deprecated
  its `ring` provider in 0.23.48 because it has no post-quantum key exchange, and removed it in
  [rustls/rustls#3499](https://github.com/rustls/rustls/pull/3499). Crates that use rustls
  themselves must switch as well: drop the rustls `ring` feature and replace `rustls::crypto::ring`
  with `rustls::crypto::aws_lc_rs`. With both providers enabled, rustls has no default provider and
  creating the Kubernetes client panics ([#1353]).

[#1353]: https://github.com/stackabletech/operator-rs/pull/1353

## [0.2.1] - 2026-11-03

Note: There are only dependency bumps in this release.

## [0.2.0] - 2026-10-14

### Changed

- BREAKING: Replace serde_yaml with yaml_serde ([#1298]).
  The `source` field of `yaml::Error::SerializeYaml` changed from `serde_yaml::Error` to
  `yaml_serde::Error`. `yaml_serde` is a drop-in replacement, so users only need to adjust the
  dependency and imports.

[#1298]: https://github.com/stackabletech/operator-rs/pull/1298

## [0.1.2] - 2026-07-06

Note: There are only dependency bumps in this release.

## [0.1.1] - 2026-06-03

Note: There are only dependency bumps in this release.

## [0.1.0] - 2025-10-06

### Changed

- BREAKING: Switch from `chrono` to `jiff` crate. This was done to follow the `kube` crate ([#1138]).

[#1138]: https://github.com/stackabletech/operator-rs/pull/1138

## [0.0.3] - 2025-10-06

### Added

- Add conversion implementations between `Duration` and `chrono::TimeDelta` ([#1103]).

[#1103]: https://github.com/stackabletech/operator-rs/pull/1103

## [0.0.2] - 2025-08-21

### Added

- Some modules have been moved into the `stackable-shared` crate, so that they can also be
  used in `stackable-certs` and `stackable-webhook` ([#1074]):
  - The module `stackable_operator::time` has moved to `stackable_operator::shared::time`
  - The module `stackable_operator::commons::secret` has moved to `stackable_operator::shared::secret`

[#1074]: https://github.com/stackabletech/operator-rs/pull/1074

## [0.0.1]

### Added

- Add YAML and CRD helper functions and traits ([#883]).

[#883]: https://github.com/stackabletech/operator-rs/pull/883
