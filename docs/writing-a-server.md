# Writing your first easyos server

This page is the day-1 guide for a userland server developer. It assumes the
capability microkernel, `easyrt`, and the per-client **session** model are
already in place (they are). By the end you will have a server that:

* is discovered by capability (no numeric ids),
* serves many isolated clients concurrently,
* returns real errors (`Err(errno)`) instead of ambiguous zeros,
* survives a crashing client, and whose clients survive *your* crash.

## 0. The 60-second mental model

```
client ──OPEN──▶ server OPEN endpoint         (one capability, granted at boot)
client ◀─cap──── server mints a per-client session endpoint
client ──Call──▶ session endpoint             (op + words + optional SharedBuffer)
client ◀─word── one-word reply envelope       (Reply::ok(v) | Reply::err(errno))
```

You write **one trait impl** and let the runtime own the loop:

```rust
impl e::Server for MySrv {
    fn handle(&mut self, req: e::Request) -> e::Action { /* your logic */ }
}
```

`e::serve_server_session(open_ep, MySrv { .. })` does everything else: accepting
opens, demultiplexing clients, reaping clients that crash, and replying to the
exact caller (seL4 one-shot reply capability — you can never reply to the wrong
client).

## 1. Scaffold

```sh
cd build/deps/easy-os-servers
cp -r templates/server my_service
# edit my_service/Cargo.toml: replace {{name}} with my_service
# edit my_service/src/main.rs: rename {{Name}}Srv, implement handle()
# add "my_service" to the workspace `members` list in Cargo.toml
```

Build just your crate (fast, offline):

```sh
cargo build --release --offline -p my_service
```

## 2. Define your protocol

Keep opcodes in a `proto` module imported by BOTH your server and its clients —
never magic numbers on the wire.

```rust
pub mod proto {
    pub const OP_ECHO: u32 = 1;
}
```

A request is `[op, word1, word2, ...]` plus, optionally, the caller's
`SharedBuffer` capability (for bulk data — zero-copy, see §5). `req` gives you:

| field        | meaning                                                        |
|--------------|----------------------------------------------------------------|
| `req.session`| this client's slot (0..MAX_SESSIONS) — index your per-client state |
| `req.op`     | your opcode                                                    |
| `req.arg`    | small scalar, or the buffer length for dataspace ops           |
| `req.data`   | `Option<SharedBuffer>` if the caller passed one                |
| `req.words`  | remaining request words after op/arg                           |

## 3. Reply with the envelope (status vs data)

A reply is ONE word. Use the envelope so callers can distinguish "returned 0"
from "failed":

```rust
Ok(v)    => e::Action::Reply(e::Reply::ok(v).word()),
Err(err) => e::Action::Reply(e::Reply::err(err).word()),
```

Errnos live in `e::fs::ERR_*` (`NOENT, IO, INVAL, NOSPC, ROFS, ISDIR, ...`). A
client decodes with `e::decode_reply(word) -> Result<u64, u32>`.

> Why: the old protocol made "0" mean both *empty* and *missing*. The envelope
> removes that class of bug from every server automatically.

## 4. Write the client side

```rust
let sess = e::ClientSession::open(open_ep, my_reply_ep)?;   // handshake
let rep  = sess.rpc(proto::OP_ECHO, 0);                     // one RPC
match e::decode_reply(rep) { Ok(v) => .., Err(errno) => .. }
```

For the recommended liveness-safe form on a plain endpoint:

```rust
match e::call_checked(send_ep, reply_ep, word, /*ticks*/ 100) {
    Ok(v)        => { /* real reply */ }
    Err(e::CALL_PEER_DIED) => { /* server crashed — recover */ }
    Err(e::CALL_TIMEOUT)   => { /* server wedged — recover */ }
    Err(_) => {}
}
```

## 5. Bulk data (zero-copy)

For large payloads, exchange a `SharedBuffer` capability instead of words:

* client: `sess.call_buffer(OP, &[len], &buf)` sends the buffer cap with the call;
* server: `req.data` is the mapped `Option<SharedBuffer>` — read/write it in place.

The fs servers show the full pattern (path in the buffer header, payload after).

## 6. Test in isolation (no full boot image)

`tests/run_one.sh <crate>` builds your crate, packages it as the boot `init` with
a stock mock client, boots QEMU, and fails on a non-zero exit. Use it as your edit
loop; only add a full `*_regress.sh` when you have a real multi-service scenario.

```sh
bash tests/run_one.sh my_service
```

## 7. Crash resilience — what you get for free

| scenario                         | what happens                                            |
|----------------------------------|---------------------------------------------------------|
| a **client** crashes (no CLOSE)  | `serve_server_session` reaps its session slot (`reap_dead`) |
| **you** crash mid-call           | the blocked caller's `Call` returns `CALL_PEER_DIED`     |
| you wedge (never reply)          | the caller's `call_checked` returns `CALL_TIMEOUT`       |

You do not implement any of this — it is in the runtime + kernel.

## 8. Checklist before you ship

- [ ] opcodes in a shared `proto` module (no literals on the wire)
- [ ] every reply goes through `Reply::ok` / `Reply::err`
- [ ] per-client state keyed by `req.session`, not global
- [ ] `tests/run_one.sh <crate>` passes
- [ ] a `*_regress.sh` added to the suite if it composes with other services
