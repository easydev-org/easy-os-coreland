# templates/server — copy-me skeleton for a new easyos server

A minimal, correct starting point for a userland server. It compiles and boots
today (see `skeletondemo`, generated from it, which passes `tests/run_one.sh`).

## Use it

```sh
cd build/deps/easy-os-servers
cp -r templates/server my_service
sed -i 's/{{name}}/my_service/g; s/{{Name}}/My/g' my_service/Cargo.toml my_service/src/main.rs
# add "my_service" to the workspace `members` in ../Cargo.toml
cargo build --release --offline -p my_service
bash tests/run_one.sh my_service        # isolated smoke test
```

Read `../../docs/writing-a-server.md` for the full guide (protocol, reply
envelope, per-client state, bulk data, crash resilience).

## What the skeleton shows

- `impl e::Server for XxSrv { fn handle(&mut self, req) -> e::Action }` — the one
  abstraction; the runtime owns the receive loop, client demux, and reply.
- A `proto` module with opcodes shared by server and clients (no magic numbers).
- The reply envelope: `Reply::ok(v)` / `Reply::err(errno)` so callers can tell
  "returned 0" from "failed".
- `serve_server_session(open_ep, ..)` — per-client Genode-style sessions, with
  crashing clients reaped for free.
