# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.16.0] - 2026-12-10

### Changed

- BREAKING: Use `aws-lc-rs` instead of `ring` as the rustls crypto provider. rustls deprecated
  its `ring` provider in 0.23.48 because it has no post-quantum key exchange, and removed it in
  [rustls/rustls#3499](https://github.com/rustls/rustls/pull/3499). Crates that use rustls
  themselves must switch as well: drop the rustls `ring` feature and replace `rustls::crypto::ring`
  with `rustls::crypto::aws_lc_rs`. With both providers enabled, rustls has no default provider and
  creating the Kubernetes client panics ([#1353]).

### Fixed

- BREAKING: Structs now respect the version-level `skip(from)` flag, e.g. `version(name = "v1alpha1", skip(from))`.
  Previously, only enums respected it, so the `From` impls between the flagged and the next version
  were still generated for structs, which conflicted with manual implementations. Likewise, enums now
  respect the module-level `skip(from)` flag ([#1344]).

[#1344]: https://github.com/stackabletech/operator-rs/pull/1344
[#1353]: https://github.com/stackabletech/operator-rs/pull/1353

## [0.15.0] - 2026-12-02

### Added

- Add support for the `removed` field action, which removes a field in a particular version.
  Removed fields are not tracked when `experimental_conversion_tracking` is enabled yet.
  It doesn't support enum variants either for now ([#1324]).

### Fixed

- The `changedValues` field of the generated tracking status is no longer required and isn't
  serialized when empty. Previously, patching the status of objects created directly in the storage
  version failed, as they never pass through the conversion webhook ([#1325]).
  We also reduced "clutter" in the CR's status by only serializing tracking information into the status
  in case something was actually tracked.
- The CRD schema of tracked values (`value` and `downgradedValue`) now accepts any JSON value instead
  of only objects. Previously, patching the status failed for tracked non-object values, such as
  strings ([#1326]).
- The generated tracking status now respects the `schemars` and `serde` crate overrides. Previously,
  it failed to compile if these crates were not direct dependencies ([#1326]).

[#1324]: https://github.com/stackabletech/operator-rs/pull/1324
[#1325]: https://github.com/stackabletech/operator-rs/pull/1325
[#1326]: https://github.com/stackabletech/operator-rs/pull/1326

## [0.14.0] - 2026-11-03

### Added

- Add support to provide the `previous_docs` argument in the `deprecated` action ([#1314]).
- Add public `ExtractIfExt` trait ([#1306]).
- Re-add support for generics in tracking impls ([#1304]).
- Add support to provide `#[versioned(crd(selectable = "..."))]` arguments to configure selectable fields ([#1312]).
- Add support to provide `#[versioned(crd(printcolumn(...)))]` arguments to configure additional printer columns ([#1318]).
- Track fields which changed their type when `experimental_conversion_tracking` is enabled. The
  tracked value is only applied on upgrade if the field was not changed in the older version
  ([#1296]).

### Changed

- BREAKING: Rename the `since` argument of all three actions (added, changed, and deprecated) to `in` ([#1311]).
- BREAKING: Rename all `from_` arguments to `previous_` ([#1313]).
- BREAKING: `stackable_versioned::ChangedValue`'s `value` field type is now `serde_json::Value` instead
  of `yaml_serde::Value` ([#1307]).

### Fixed

- Fix how the generated code (de)serializes enums in the tracking status ([#1307]).
- Correctly handle tracked per-version changes across multiple containers ([#1306]).

### Removed

- BREAKING: Remove unused `yaml_serde` crate override ([#1309]).

[#1296]: https://github.com/stackabletech/operator-rs/pull/1296
[#1304]: https://github.com/stackabletech/operator-rs/pull/1304
[#1306]: https://github.com/stackabletech/operator-rs/pull/1306
[#1307]: https://github.com/stackabletech/operator-rs/pull/1307
[#1309]: https://github.com/stackabletech/operator-rs/pull/1309
[#1311]: https://github.com/stackabletech/operator-rs/pull/1311
[#1312]: https://github.com/stackabletech/operator-rs/pull/1312
[#1313]: https://github.com/stackabletech/operator-rs/pull/1313
[#1314]: https://github.com/stackabletech/operator-rs/pull/1314
[#1318]: https://github.com/stackabletech/operator-rs/pull/1318

## [0.13.0] - 2026-10-14

### Changed

- BREAKING: Replace serde_yaml with yaml_serde ([#1298]).
  The `#[versioned(crates(serde_yaml))]` argument got renamed to `yaml_serde`. Users of this argument need to at least
  adjust the name. They can keep using `serde_yaml` (with an import alias), or switch to `yaml_serde`, which is a
  drop-in replacement.

[#1298]: https://github.com/stackabletech/operator-rs/pull/1298

## [0.12.0] - 2026-10-12

### Added

- Add `from_docs` argument to the `changed()` action to provide the previous doc comments of an item ([#1293]).
- Add `#[versioned(hint(map))]` to provide a hint for map types during conversion ([#1285]).
- Emit generics in plain `From` impl ([#1284]).
- Support tracking changes through enums when `experimental_conversion_tracking` is enabled.
  Variants containing versioned structs or enums need to be marked with `#[versioned(nested)]`
  ([#1294]).

### Changed

- BREAKING: With `experimental_conversion_tracking` enabled, versioned enums only implement
  `TrackingFrom` instead of `From`, in line with structs. Fields using versioned enums need to be
  marked with `#[versioned(nested)]` ([#1294]).

### Fixed

- Fix `From` impls of enum variants with multiple unnamed fields ([#1294]).

[#1284]: https://github.com/stackabletech/operator-rs/pull/1284
[#1285]: https://github.com/stackabletech/operator-rs/pull/1285
[#1293]: https://github.com/stackabletech/operator-rs/pull/1293
[#1294]: https://github.com/stackabletech/operator-rs/pull/1294

## [0.11.1] - 2026-07-06

Note: There are only dependency bumps in this release.

## [0.11.0] - 2026-06-22

### Added

- BREAKING: Add a required `#[versioned(crd(doc = "..."))]` argument that sets the root
  description of the generated CRD. It is required so that every CRD carries a meaningful
  description instead of the generic auto-generated one ([#1228]).

[#1228]: https://github.com/stackabletech/operator-rs/pull/1228

## [0.10.0] - 2026-04-27

### Added

- BREAKING: The `versioned` macro now automatically generates tests to test roundtrip converts for
  every versioned struct. This requires you to implement the `RoundtripTestData` trait for all
  structs, which returns some test data to be used for the roundtrip tests.
  Read on the `RoundtripTestData` documentation for details ([#1172]).

[#1172]: https://github.com/stackabletech/operator-rs/pull/1172

## [0.9.0] - 2026-04-07

### Added

- Add support to override kube crate ([#1173]).
- Add support to provide `#[versioned(crd(scale(...)))]` argument to enable the `/scale` subresource ([#1185]).

[#1173]: https://github.com/stackabletech/operator-rs/pull/1173
[#1185]: https://github.com/stackabletech/operator-rs/pull/1185

## [0.8.3] - 2025-10-23

### Fixed

- Fix inconsistent use of `.into()` functions in enum `From` impls with variant data ([#1109]).

[#1109]: https://github.com/stackabletech/operator-rs/pull/1109

## [0.8.2] - 2025-09-09

### Added

- Add new `#[versioned(hint)]` argument to provide type hints for struct fields ([#1089]).
  - `#[versioned(hint(option))]` for fields wrapped in an `Option`. Generates `.map(Into::into)`.
  - `#[versioned(hint(vec))]` for fields wrapped in an `Vec`. Generates `.into_iter().map(Into::into).collect()`.

### Fixed

- Correctly emit enum variant fields in `From` impl blocks ([#1086]).

[#1086]: https://github.com/stackabletech/operator-rs/pull/1086
[#1089]: https://github.com/stackabletech/operator-rs/pull/1089

## [0.8.1] - 2025-08-21

### Fixed

- Replace the hardcoded `::stackable_versioned` path in the `tracking_from` function with the configurable crate override ([#1079]).

[#1079]: https://github.com/stackabletech/operator-rs/pull/1079

## [0.8.0] - 2025-07-10

### Added

- Add support for conversion tracking ([#1056]).
  - Add new `nested` attribute which can be applied to struct fields to be able
    to track nested conversions in sub structs.
  - Re-introduce `skip` arguments: `skip(from, object_from, merged_crd, try_convert)`. Consult the
    documentation for details about these flags and where they can be applied.
- Add support for CRD conversions via ConversionReviews ([#1050], [#1061]).
  - Add new `try_convert` function to convert objects received via a ConversionReview.
  - Add new `enable_tracing` option to `#[versioned(k8s(options(...)))]`.
  - Add a `<Object>Version` enum with `from_api_version`, `as_version_str` and `as_api_version_str`
    functions.
- Implement basic ground work for downgrading custom resources ([#1033]).
  - Emit `From` implementations to downgrade custom resource specs.
  - Emit a status struct to be able to track values required during downgrades and upgrades of
    custom resources. The generation of code for this feature is opt-in and must be enabled by
    adding the `k8s(options(experimental_conversion_tracking))` flag.
  - Add `versioned` crate override to `k8s(crates())` to specify a custom import path. This override
    will not be passed to the `#[kube()]` attribute, but will only be available to internal
    `#[versioned]` macro code.
- Add `kube_client` crate override to `k8s(crates())` to specify a custom import path. This override
  will not be passed to the `#[kube()]` attribute, but will only be available to internal
  `#[versioned]` macro code ([#1038]).

### Changed

- Introduce various breaking changed to the macro attribute interface ([#1056]).
  - BREAKING: The macro can only be applied to modules now.
  - BREAKING: Crate overrides are now done at the module level, not the container level.
  - BREAKING: Top-level CRD specs now use `crd(...)` instead of `k8s(...)`.
- BREAKING: The (optional) status of a CRD needs to implement `Default` ([#1056]).
- BREAKING: The version enum used in `merged_crd` is now suffixed with `Version` ([#1050]).
- BREAKING: The `convert_with` parameter of the `changed()` action was renamed and split into two
  parts to be able to control the conversion during upgrades and downgrades: `upgrade_with` and
  `downgrade_with` ([#1033]).

### Fixed

- Fix incorrectly generated match arms for the version enum ([#1065]).
- Fix regression introduced in [#1033]. The `#[kube(status = ...)]` attribute is generated correctly
  again ([#1046]).
- Correctly handle fields added in later versions ([#1031]).
- BREAKING: Unsupported items in a versioned module now emit an error instead of silently being dropped ([#1059]).

### Removed

- BREAKING: The `#[versioned(k8s(skip(merged_crd)))]` flag has been removed ([#1050]).
- BREAKING: Remove unused `AsVersionStr` trait ([#1033]).

### Miscellaneous

- Fix and add snapshot/compile tests for Kubernetes-specific features ([#1033]).
- Combine snapshot and compile tests ([#1041]).

[#1031]: https://github.com/stackabletech/operator-rs/pull/1031
[#1033]: https://github.com/stackabletech/operator-rs/pull/1033
[#1038]: https://github.com/stackabletech/operator-rs/pull/1038
[#1041]: https://github.com/stackabletech/operator-rs/pull/1041
[#1046]: https://github.com/stackabletech/operator-rs/pull/1046
[#1050]: https://github.com/stackabletech/operator-rs/pull/1050
[#1056]: https://github.com/stackabletech/operator-rs/pull/1056
[#1059]: https://github.com/stackabletech/operator-rs/pull/1059
[#1061]: https://github.com/stackabletech/operator-rs/pull/1061
[#1065]: https://github.com/stackabletech/operator-rs/pull/1065

## [0.7.1] - 2025-04-02

### Fixed

- Correctly emit generic type parameter defaults in enum/struct definition blocks ([#991]).

[#991]: https://github.com/stackabletech/operator-rs/pull/991

## [0.7.0] - 2025-03-17

### Changed

- Change `status` field type to `syn::Path` in `KubernetesArguments` and `KubernetesOptions` ([#982]).

[#982]: https://github.com/stackabletech/operator-rs/pull/982

## [0.6.0] - 2025-02-28

### Added

- Add support for re-emitting and merging modules defined in versioned modules ([#971]).
- Add basic support for generic types in struct and enum definitions ([#969]).

### Changed

- BREAKING: Move `preserve_module` option into `options` to unify option interface ([#961]).

[#961]: https://github.com/stackabletech/operator-rs/pull/961
[#969]: https://github.com/stackabletech/operator-rs/pull/969
[#971]: https://github.com/stackabletech/operator-rs/pull/971

## [0.5.1] - 2025-02-14

### Added

- Add support for multiple k8s `shortname` arguments ([#958]).

[#958]: https://github.com/stackabletech/operator-rs/pull/958

## [0.5.0] - 2024-12-03

### Added

- Use visibility of container definition or module for generated CRD enum ([#923]).
- Add support to apply the `#[versioned()]` macro to modules to version all contained items at
  once ([#891]).
- Add support for passing a `status`, `crates`, and `shortname` arguments through to the `#[kube]`
  derive attribute ([#914]).
- Add support for overriding `kube::core` and `k8s_openapi` in generated code ([#914]).

### Removed

- BREAKING: Remove {write,print}_merged_crd functions ([#924]).
- BREAKING: Remove the `CustomResource` derive ([#914]).

### Changed

- Simplify crate override handling and generation ([#919]).
- Bump Rust to 1.82.0 ([#891]).
- Refactor the Override type ([#922]).

### Fixed

- Emit correct enum ident based on kube/k8s kind argument ([#920]).
- Generate Kubernetes code independent of container order ([#913]).
- Correctly emit Kubernetes code when macro is used on modules ([#912]).
- Use `.into()` on all field conversions ([#925]).
- Remove invalid type comparison on field conversion because the semantics are unknown ([#925]).
- Check whether to skip all from impls when versioning a module ([#926]).

[#891]: https://github.com/stackabletech/operator-rs/pull/891
[#912]: https://github.com/stackabletech/operator-rs/pull/912
[#913]: https://github.com/stackabletech/operator-rs/pull/913
[#914]: https://github.com/stackabletech/operator-rs/pull/914
[#919]: https://github.com/stackabletech/operator-rs/pull/919
[#920]: https://github.com/stackabletech/operator-rs/pull/920
[#922]: https://github.com/stackabletech/operator-rs/pull/922
[#923]: https://github.com/stackabletech/operator-rs/pull/923
[#924]: https://github.com/stackabletech/operator-rs/pull/924
[#925]: https://github.com/stackabletech/operator-rs/pull/925
[#926]: https://github.com/stackabletech/operator-rs/pull/926

## [0.4.1] - 2024-10-23

### Added

- Add basic handling for enum variants with data ([#892]).

### Fixed

- Accept a wider variety of formatting styles in the macro testing regex ([#892]).

[#892]: https://github.com/stackabletech/operator-rs/pull/892

## [0.4.0] - 2024-10-14

### Added

- Add YAML serialization for merged CRD schema. The schema can now be printed to stdout or written
  to file ([#884]).
- Add snapshot tests to verify generated code matches expected output ([#881]).

[#881]: https://github.com/stackabletech/operator-rs/pull/881
[#884]: https://github.com/stackabletech/operator-rs/pull/884

## [0.3.0] - 2024-09-26

### Added

- Add forwarding of `singular`, `plural`, and `namespaced` arguments in `k8s()`
  ([#873]).
- Generate a `Version` enum containing all declared versions as variants
  ([#872]).

### Changed

- BREAKING: The `merged_crd` function now accepts `Self` instead of a dedicated
  `Version` enum ([#875]).
- The `merged_crd` associated function now takes `Version` instead of `&str` as
  input ([#872]).

[#872]: https://github.com/stackabletech/operator-rs/pull/872
[#873]: https://github.com/stackabletech/operator-rs/pull/873
[#875]: https://github.com/stackabletech/operator-rs/pull/875

## [0.2.0] - 2024-09-19

### Added

- Add `from_name` parameter validation ([#865]).
- Add new `from_type` parameter to `changed()` action ([#844]).
- Pass through container and item attributes (including doc-comments). Add
  attribute for version specific docs ([#847]).
- Forward container visibility to generated modules ([#850]).
- Add support for Kubernetes-specific features ([#857]).
- Add `use super::*` to version modules to be able to use imported types
  ([#859]).

### Changed

- BREAKING: Rename `renamed()` action to `changed()` and renamed `from`
  parameter to `from_name` ([#844]).
- Bump syn to 2.0.77 ([#857]).

### Fixed

- Report variant rename validation error at the correct span and trim underscores
  from variants not using PascalCase ([#842]).
- Emit correct struct field types for fields with no changes (NoChange) ([#860]).

[#842]: https://github.com/stackabletech/operator-rs/pull/842
[#844]: https://github.com/stackabletech/operator-rs/pull/844
[#847]: https://github.com/stackabletech/operator-rs/pull/847
[#850]: https://github.com/stackabletech/operator-rs/pull/850
[#857]: https://github.com/stackabletech/operator-rs/pull/857
[#859]: https://github.com/stackabletech/operator-rs/pull/859
[#860]: https://github.com/stackabletech/operator-rs/pull/860
[#865]: https://github.com/stackabletech/operator-rs/pull/865

## [0.1.1] - 2024-07-10

### Added

- Add support for versioned enums ([#813]).
- Add collision check for renamed fields ([#804]).
- Add auto-generated `From<OLD> for NEW` implementations ([#790]).

### Changed

- Remove duplicated code and unified struct/enum and field/variant code ([#820]).
- Change from derive macro to attribute macro to be able to generate code
  _in place_ instead of _appending_ new code ([#793]).
- Improve action chain generation ([#784]).
- Bump rust-toolchain to 1.79.0 ([#822]).

[#784]: https://github.com/stackabletech/operator-rs/pull/784
[#790]: https://github.com/stackabletech/operator-rs/pull/790
[#793]: https://github.com/stackabletech/operator-rs/pull/793
[#804]: https://github.com/stackabletech/operator-rs/pull/804
[#813]: https://github.com/stackabletech/operator-rs/pull/813
[#820]: https://github.com/stackabletech/operator-rs/pull/820
[#822]: https://github.com/stackabletech/operator-rs/pull/822

## [0.1.0] - 2024-05-08

### Changed

- Bump Rust dependencies and GitHub Actions ([#782]).

[#782]: https://github.com/stackabletech/operator-rs/pull/782
