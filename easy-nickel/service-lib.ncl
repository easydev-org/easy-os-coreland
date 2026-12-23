# easy-nickel/service-lib.ncl — shared declarative service constructor.
#
# Every server repository carries a `service.ncl` (flake-style, like flake.nix)
# that calls `lib.mkService { ... }` and exposes `apply`:
#
#   service.ncl:
#     lib.mkService {
#       name = "displayd",
#       provides = [ { kind = 8, name = "fb" } ],
#       requires = [ { kind = "own_ep" }, { kind = "alloc_frame", bits = 22 } ],
#       options = { width | default = 64, height | default = 48 },
#       env_of = fun opts => [ "DISPLAY_GEO=%{std.string.from_number opts.width}:..." ],
#     }
#
#   system.ncl:
#     let displayd = import "./displayd/service.ncl" in
#     { generation = 2, services = [ displayd.apply { options = { width = 128 } } ] }
#
# `apply ov` merges the override record `ov` over the defaults:
#   * `ov.options` is merged over the declared option defaults (Nickel `&`
#     record merge; defaults use `| default = ...` so an override only replaces
#     the value, never conflicts);
#   * `env` / `argv` are recomputed from the final options via `env_of` /
#     `argv_of` unless the override passes them explicitly;
#   * `resources_of` (optional) maps options onto scheduler resources
#     (`sc_budget`, `sc_period`, `priority`) unless overridden explicitly;
#   * every other record field (`enabled`, `deps`, `flags`, `restart`,
#     `sc_budget`, `sc_period`, `priority`, ...) is a plain override.
#
# The record returned by `apply` is exactly the per-service record consumed by
# `easy-manifests` (deserialized into `SvcOverride`).
{
  mkService =
    fun decl =>
      let drop = fun r f => if std.record.has_field f r then std.record.remove f r else r in
      let opt_defaults =
        if std.record.has_field "options" decl then decl.options else {}
      in
      let has_env_of = std.record.has_field "env_of" decl in
      let has_argv_of = std.record.has_field "argv_of" decl in
      let has_req_of = std.record.has_field "requires_of" decl in
      let has_res_of = std.record.has_field "resources_of" decl in
      let env_of =
        if has_env_of then decl.env_of else (fun _opts => [])
      in
      let argv_of =
        if has_argv_of then decl.argv_of else (fun _opts => [])
      in
      let resources_of =
        if has_res_of then decl.resources_of else (fun _opts => {})
      in
      let requires_of =
        if has_req_of then decl.requires_of else (fun _opts => [])
      in
      let base =
        drop (drop (drop (drop (drop decl "options") "env_of") "argv_of") "resources_of") "requires_of"
      in
      let full =
        {
          version | default = "0.1.0",
          kind | default = "server",
          provides | default = [],
          requires | default = [],
          deps | default = [],
          flags | default = [],
          env | default = [],
          argv | default = [],
          restart | default = "on_fault",
          sc_budget | default = 0,
          sc_period | default = 0,
          priority | default = 0,
          enabled | default = true,
          options = opt_defaults,
        } & base
      in
      full
      & {
        apply =
          fun ov =>
            let given_opts =
              if std.record.has_field "options" ov then ov.options else {}
            in
            let opts = opt_defaults & given_opts in
            let rest = drop ov "options" in
            let merged = full & rest in
            let res = resources_of opts in
            let env_final =
              if std.record.has_field "env" rest then
                rest.env
              else if has_env_of then
                env_of opts
              else
                merged.env
            in
            let argv_final =
              if std.record.has_field "argv" rest then
                rest.argv
              else if has_argv_of then
                argv_of opts
              else
                merged.argv
            in
            let requires_final =
              if std.record.has_field "requires" rest then
                rest.requires
              else if has_req_of then
                requires_of opts
              else
                merged.requires
            in
            let pick = fun f =>
              if std.record.has_field f rest then
                rest."%{f}"
              else if std.record.has_field f res then
                res."%{f}"
              else
                merged."%{f}"
            in
            {
              name | default = merged.name,
              version | default = merged.version,
              kind | default = merged.kind,
              provides | default = merged.provides,
              requires | default = requires_final,
              deps | default = merged.deps,
              flags | default = merged.flags,
              restart | default = merged.restart,
              enabled | default = merged.enabled,
              options | default = opts,
              env | default = env_final,
              argv | default = argv_final,
              sc_budget | default = pick "sc_budget",
              sc_period | default = pick "sc_period",
              priority | default = pick "priority",
            },
      },
}
