# Declarative services: `service.ncl` + `easy-manifests`

Every server repository carries a flake-style **`service.ncl`** next to its
`Cargo.toml`/`src/service.rs`. The system configuration (`examples/system.ncl`)
imports those files directly with Nickel ("let displayd = import
\"../displayd/service.ncl\" in ...") and calls `apply { ... }`. No generated
JSON sits in between: `easy-manifests` evaluates the Nickel system config
in-process with `nickel-lang-core` and deserializes it into the manifest.

## `service.ncl`

`service.ncl` calls the shared constructor `easy-nickel/service-lib.ncl`:

```nickel
let lib = import "../easy-nickel/service-lib.ncl" in
lib.mkService {
  name = "displayd",
  version = "0.1.0",
  kind = "server",
  provides = [ { kind = 14, name = "displayd" }, { kind = 8, name = "fb" } ],
  options = { width | default = 64, height | default = 48, bpp | default = 32, arena_bits | default = 22 },
  requires_of = fun opts => [ ... ],
  env_of = fun opts => [ "DISPLAY_GEO=%{std.string.from_number opts.width}:..." ],
}
```

* `options` — tunable parameters with `| default = ...`. They are lazy Nickel
  records merged with `&`; overriding a default (`options = { width = 128 }`)
  replaces that field only (no `MergeIncompatibleArgs`).
* `requires_of` / `env_of` / `argv_of` / `resources_of` — pure functions of the
  final options producing the capability list, environment (`DISPLAY_GEO=…`),
  argv, and scheduler resources. Each can be overridden explicitly per service.
* `apply override` returns the service record consumed by the manifest tool:
  `{ name, version, kind, provides, requires, options, env, argv, deps, flags,
  restart, sc_budget, sc_period, priority }`.
* `kind`: `server` (mechanism server), `driver` (device server bound to a
  seL4 device untyped), `root` (init).

## `easy-manifests`

```
easy-manifests OUT.bin --nickel system.ncl [--check] ELF_OR_DIR...
easy-manifests OUT.bin --service path/to/service.ncl ELF_OR_DIR...
```

* Inputs that are directories are scanned for ELF `.easy_svc_meta` records
  **and** for `service.ncl` files (`<dir>/service.ncl` and
  `<dir>/<repo>/service.ncl`), so declarations are pulled automatically.
* A `service.ncl` declaration is authoritative for version/provides/requires
  and the option-derived env/argv/resources; explicit per-service overrides in
  the system config still win.
* `--check` validates dependency order, interface providers, and the
  consistency between `service.ncl` and the ELF's embedded `EASYMET2` record.

`src/service.rs` (`ServiceDecl` + `embed_service!(SERVICE)`) remains the
compile-time declaration embedded in the ELF; `service.ncl` is the tunable
declaration consumed by the manifest. The `--check` consistency check fails if
the two drift apart in `provides`, `requires` or `version`.
