# Breeze HTTP Server

`http-server` is a bounded HTTP/1.1 runtime for internal Breeze services. It
is intentionally separate from the `http` client crate: the two directions
have different connection ownership, lifecycle, and observability needs.

## Data path

- Socket reads append directly into arena-backed `brz_io::Reader` segments.
  Request metadata borrows these segments; a header spanning segments is
  coalesced only over its header range for `httparse`. Fixed-length bodies stay
  in the same receive storage under `max_request_body_bytes`.
- `Request::body_view()` borrows only the completed body's bounded range,
  excluding headers and pipelined requests. This is not a streaming upload API.
- JSON parameters use `brz_json::JsonReader` directly over the segments. Strings
  within one segment borrow it; cross-segment strings and decoded escapes use
  additional arena storage for that field. No intermediate `serde_json::Value`
  tree or whole-body merge is needed.
- `Request::body()` preserves contiguous byte access for raw bodies, forms,
  and multipart. A cross-segment body is merged once on demand and cached.
- JSON responses serialize once into a `Writer`, then send its segments with a
  known `Content-Length`. `Response::segmented` also accepts an existing reader
  and sends its unread portion. Owned bytes and download streams keep their
  existing write paths.

The receive path avoids a userspace scratch-buffer-to-body copy; ordinary
socket reads still copy from the kernel. Single-segment fields borrow storage;
cross-segment fields may be copied locally. API logs borrow retained header
fields, and slow logs format at most 512 input bytes without merging the body.
Response segments are sent without concatenating the complete body.

The initial receive segment defaults to 2 KiB and is configurable through
`initial_request_segment_bytes`. Once Content-Length is validated and body
permits are acquired, up to `max_preallocated_request_body_bytes` remaining
bytes (64 KiB by default, zero to disable) are reserved in one tail segment.
Larger bodies grow incrementally but are fully received before dispatch.
Empty keep-alive connections release receive segments. Arena exhaustion still
falls back to the heap. The first segment descriptor is inline; a predictable
second descriptor shares storage with the overflow queue, which allocates only
for a third segment. Cross-segment ranges and decoded data, such as escaped JSON
strings, use stable heap owners and remain cached for repeated reads.
These bounds do not promise allocation-free requests or log backends.

Routes are prepared before body reception for timeout observation and resolved
again after reception to obtain safe borrowed captures. This currently costs
two route lookups for a complete request.
Malformed partial headers are rejected early with `httparse`. A partial header
spanning segments uses a temporary bounded header copy, released before the
next read, rather than retaining every growing prefix.

Dependencies use crates.io releases; the optional metrics dependency is pinned
to `brz-metrics =0.0.10` so one registry is shared with other Breeze SDKs.

## Transport scope

HTTP/1.1 with bounded, fixed `Content-Length` bodies and sequential request
handling per connection. Pipelined requests are supported in wire order.
Finite download streams support automatic chunked response framing or a known
`Content-Length`. Chunked request bodies, `Expect: 100-continue`, HTTP/2 and
SSE-specific behavior remain outside the native runtime contract.

`Upgrade::accept(&request, protocol, callback)` returns a validated HTTP 101
handoff response. Add protocol-specific handshake headers to that response.
After writing its head, the server transfers the owned stream and any unread
bytes to the callback, releases HTTP receive storage, and stops parsing HTTP.
The callback retains the connection permit and is cancelled by server shutdown;
the short HTTP request timeout applies only to negotiation. Protocol framing,
including the WebSocket key/version handshake and frames, belongs to the
protocol implementation. Bare informational responses cannot finish requests.

Enable `hyper` for the optional shared HTTP/1 transport. `hyper::serve` accepts
ordinary Hyper protocol services and owns upgrade negotiation, connection
limits and shutdown. `hyper::HandlerService` adapts native macro routers with
their authenticator, buffered-body limits, CORS and HTTP handler timeout.
`hyper::Mount` selects an exact configurable protocol path (optionally ending in
`/`) before ordinary handlers; its `with_cors` applies one outer policy to both.
Long polling and upgraded sessions bypass the ordinary handler timeout.
Transparent streaming proxies and Socket.IO can use this shared runtime; the
core server has no dependency on either protocol or Redis. The native listener
and its existing request path stay available without enabling Hyper.

## HTTP filters

Use `HandlerExt::with_filter` to compose transport-independent request and
response policy around any handler. A filter can short-circuit before parameter
extraction and can transform both successful and rejected responses. Nesting
filters preserves middleware ordering: request hooks run outside-in and response
hooks run inside-out.

```rust,no_run
use brz_http_server::{FilterDecision, HandlerExt, HttpFilter, Request, Response};

struct Maintenance;

impl HttpFilter for Maintenance {
    fn before(&self, request: &Request<'_>) -> FilterDecision {
        if request.path().starts_with("/internal/") {
            FilterDecision::respond(Response::empty(
                brz_http_server::StatusCode::SERVICE_UNAVAILABLE,
            ))
        } else {
            FilterDecision::Continue
        }
    }
}

# fn decorate<H: brz_http_server::Handler>(handler: H) -> impl brz_http_server::Handler {
let handler = handler.with_filter(Maintenance);
# handler
# }
```

## API macros

Enable the `macros` and `metrics` features. Define one async free function per route and use
ordinary Rust modules to organize related endpoints. Each function declares its
full path, HTTP inputs, authentication, injected dependencies, and output.
`#[api] impl` and `FromState` are no longer supported.

Declare dependency names and types once for each listener group:

```rust
use brz_http_server::{get, handlers, registry};
use std::sync::Arc;

struct AppState { name: String }
struct UserService;

registry!(dependencies(state: Arc<AppState>, users: Arc<UserService>));

#[get("/info/name", access = public)]
async fn name<'a>(#[inject(state)] application: &'a AppState) -> &'a str {
    &application.name
}

#[get("/health", access = public)]
async fn health() -> bool { true }

fn main() {
    let app_state = Arc::new(AppState { name: "example".into() });
    let user_service = Arc::new(UserService);
    let handler = handlers!(state = app_state, users = user_service).unwrap();
    // Pass handler to Server::bind(address, handler).await.
    drop(handler);
}
```

`handlers!(state, users)` is shorthand for
`handlers!(state = state, users = users)`. Argument order does not affect matching.
Each value expression is evaluated once and moved into a shared container; its
fields do not need to implement `Clone`. Use `Arc<T>` when the caller also needs
shared ownership. Dependencies must be `Send + Sync + 'static` when serving routes.
Initialize fallible or async dependencies before calling `handlers!`.

Always mark injected parameters with `#[inject(dependency_name)]`. The parameter's
local name is independent of the dependency name. `&T` borrows the stored value
with normal Rust deref coercion (for example, `Arc<T>` to `&T`); an owned `T`
clones a dependency of the same type on each invocation. `&mut T` is not
supported: shared mutable services should expose their own synchronization.
There is no automatic matching by parameter name or type and no runtime lookup.

Use the same `#[inject(dependency_name)]` for a request-bound service handle.
An owned parameter implementing `ContextBinding` for the registered service
receives the request's context. For example, `#[inject(mysql)] mysql: RequestMysql<'_>`
borrows the registered MySQL service and uses its existing connections.

Injected, authenticated, and header parameters can appear anywhere without occupying a path-capture position.
Among the remaining parameters, path captures bind first in route order and must
have the capture names. Scalars then bind query keys; one business struct binds
the body. `#[header]` reads a header with the parameter's name (without a raw
identifier's `r#` prefix); `#[header("x-api-key")]` specifies its name explicitly.
Underscores remain underscores. `Option<T>` permits a missing header; `T` requires
one. Repeated annotations and conflicting parameter sources are compile errors.
Use `#[request] request: Request<'_>` when a handler needs the complete
request, for example to inspect an open-ended family of headers in wire
order. The parameter can be used alongside `#[inject(...)]`.

The route-level `headers(...)` syntax is no longer supported. Route access defaults
to `required`: it requires exactly one `#[auth] principal: T` parameter and injects
an owned principal. `access = optional` requires `#[auth] principal: Option<T>`;
it permits missing credentials but rejects invalid credentials. `access = public`
disables authentication and forbids an `#[auth]` parameter. A parameter can use
only one input source. Functions remain directly callable with ordinary Rust
arguments, including borrowed inputs and outputs.

For a dependency-free group, use `registry!()` and `handlers!()`.
Modules enroll their functions through normal `mod` inclusion, with no filesystem
scan or module annotation. Separate listeners use explicit groups, not module
names inferred by the macros:

```rust
use brz_http_server::{get, handlers, registry};
registry!(group = admin, dependencies(label: String));

mod endpoints {
    #[brz_http_server::get("/admin/name", access = public, group = admin)]
    async fn name(#[inject(label)] label: &str) -> String { label.to_owned() }
}

fn main() {
    let handler = handlers!(label = "admin".into(); group = admin).unwrap();
    drop(handler);
}
```

The default group is `crate::http_apis`. A bare group name resolves from the crate
root; a nested registry uses its full path in both the function attribute and
`handlers!`, for example `group = crate::listeners::admin`.
Group names are logical identifiers. The macros use an internal module prefix,
so a business module can have the same name as a group, including `http_apis`.
Keep using the logical name in route attributes and `handlers!`; for a qualified
path, only the final group segment is mapped to the generated module.
`registry!(group = admin, auth = AdminAuth, dependencies(...))` fixes that group's
authenticator type; use `Server::bind_with_authenticator` to supply its instance.
Every route declares an access contract, explicitly or through the secure
`required` default. Public routes must opt out with `access = public`; optional
authentication uses `access = optional`. The macro rejects an access mode whose
`#[auth]` parameter is absent or has the wrong optionality.
`consumes` and `produces` default to `json`; `protobuf` is reserved.

`handlers!` returns `Result<Router<A>, RegistryError>` and rejects conflicting
routes before serving. Each endpoint's adapter shares the group's container.
The existing indexed dispatch, 404/405 responses, authentication, borrowed JSON,
streaming responses, and metrics remain available.


A function can combine injected state with path, query, body, and header inputs:

```rust,no_run
use brz_http_server::{ApiResult, post, registry};
use serde::{Deserialize, Serialize};

struct AppState;
registry!(dependencies(state: AppState));

#[derive(Deserialize)]
struct UpdateUser<'a> { name: &'a str }
#[derive(Serialize)]
struct UserView<'a> { id: u64, name: &'a str }

#[post("/v1/users/:id", access = public)]
async fn update<'a>(
    #[inject(state)] _state: &AppState,
    id: u64,
    verbose: Option<bool>,
    input: UpdateUser<'a>,
    #[header("x-trace-id")] trace_id: Option<&'a str>,
) -> ApiResult<UserView<'a>> {
    let _ = (verbose, trace_id);
    Ok(UserView { id, name: input.name })
}
```

Invalid parameters return `400`; JSON body routes reject non-JSON content types
with `415`. Query strings are URL-decoded and `Vec<T>` receives repeated keys.
Path routing establishes segment boundaries from raw `/` bytes before decoding
each segment, so `%2F` stays within one capture and is passed to the function as
`/`. Path captures and query values are each percent-decoded exactly once.
`Query<T>`, `Form<T>`, `Multipart`, `Body`, and `&[u8]` retain their existing
query/body extraction behavior. Business failures use `ApiResult<T>` and
`ApiError`, while custom statuses, redirects, and streams remain supported.

See [the function API guide](docs/function-api.md) for compile-time diagnostics
and [the router design](docs/router-buckets.md) for matching and allocation details.

## Authentication

Authentication is a typed API parameter, not a raw `Authorization` header in a
business method. Access is secure by default: an omitted `access` option means
`access = required` and requires `#[auth] actor: T`. `access = optional` requires
`#[auth] actor: Option<T>`; it treats absent credentials as `None` but rejects
malformed credentials with `401`. `access = public` forbids `#[auth]` and does not
invoke the authenticator.

```rust,no_run
use std::future::Future;

use brz_http_server::{AuthFailure, AuthRequest, Authenticator};
use serde::Serialize;

struct Actor {
    user_id: u64,
}

struct InternalAuth;

impl Authenticator<Actor> for InternalAuth {
    fn authenticate<'a>(
        &'a self,
        request: AuthRequest<'a>,
    ) -> impl Future<Output = Result<Actor, AuthFailure>> + Send + 'a {
        async move {
            let Some(value) = request.header("x-internal-token") else {
                return Err(AuthFailure::missing_credentials("Internal"));
            };
            if value != b"trusted" {
                return Err(AuthFailure::invalid_credentials("Internal"));
            }
            Ok(Actor { user_id: 42 })
        }
    }
}

#[derive(Serialize)]
struct UserView {
    id: u64,
}

#[derive(Serialize)]
struct HealthView {
    ok: bool,
}

brz_http_server::registry!(auth = InternalAuth);

#[brz_http_server::get("/v1/users/:id")]
async fn get(id: u64, #[auth] actor: Actor) -> UserView {
    let _caller = actor.user_id;
    UserView { id }
}

#[brz_http_server::get("/v1/users/health", access = public)]
async fn health() -> HealthView { HealthView { ok: true } }
```

Start it with `Server::bind_with_authenticator(addr, handlers!()?, InternalAuth).await?`.

`AuthRequest` exposes only method, path, headers, and peer address; the body
remains unavailable to authentication. An authenticator must return an owned
principal. A JWT implementation can implement `Authenticator<Jwt<User>>`, yielding
an `#[auth] actor: Jwt<User>` business parameter without coupling the core server
to a particular JWT or crypto library. One authenticator type may implement
`Authenticator<P>` for multiple principal types.

JSON response encoding uses one serialization pass into arena segments. The
API macro keeps the JSON reader alive across the business handler's awaits and
until borrowed response fields have been serialized. Manual handlers can use
`let json = request.json_body(); let input: Params<'_> = json.decode()?;` with
`Params` deriving `Deserialize`. Each JSON reader has an independent cursor;
raw body access remains available after parsing, including on rejection paths.

## API metrics

The `metrics` feature enables route metrics and the `brz-metrics` dependency.
Without it, metric recording compiles out.

Exported function routes lazily register one `brz-metrics` entry when the
route first matches, with type `API` and the route template as its name:

```text
API /users/:id
```

This entry counts **all observed requests**, including 2xx, 3xx, 4xx, 5xx,
and timeouts. Responses below 400 are successful; 4xx, 5xx, and timeouts are
errors. A timeout contributes once to the total and error groups. Slow requests
use the service policy (200 ms), including slow errors. Each route exposes six cumulative Prometheus
counters through the new metrics reader: counts and duration sums for all,
failed, and slow requests.

HTTP response counts are included in `brz_req_total` with an exact status label:

```text
brz_req_total{type="API",name="/users/:id",status_code="503"} 12
brz_req_total{type="API",name="/users/:id",status_code="timeout"} 1
```

The API's unlabeled request-total sample is suppressed. Sum status labels to
obtain the overall request rate; error/slow counts and duration sums remain
route-level totals. `brz_api_resp_total` and `brz_api_timeout_total` are removed.
Server timeouts count once as `timeout`, including when a 408 is generated;
normal business responses of 408/504 retain their numeric status. A timeout
always counts as an error and counts as slow only at or above 200 ms.

There is no status-class label or `API5XX` type. Code-specific handles are created
only when that code is first observed; later observations use the existing sparse
`OnceLock` cache without registration locks. This export change adds no allocation
to request recording. Each observed code adds one series rather than six.
`ApiMetrics` is `Clone` rather than `Copy`, sharing its status cache between observations.

Different IDs and query strings share the template's slot; methods on the same
template and repeated server registrations also share it. There is no per-request
metric-name allocation or registration after the handle has initialized.

The metric records the final response status once, before socket writing. It
includes authentication/extraction rejections, matched-path 405 responses,
serialization failures, and body/handler timeouts after route identification.
Latency spans route identification through response construction. Download
completion and socket-write errors are not a second API observation. Unknown
routes, failures before route identification, and closed connections producing
no response do not create API entries.

The manifest currently pins `brz-metrics` to version `0.0.9`. The cumulative
Prometheus reader is developed in the sibling metrics checkout; validate the
combined changes using Cargo's local dependency patch until that metrics change
is published and the pinned dependency is upgraded:

```sh
cargo test --all-features --test api_metrics \
  --config 'patch.crates-io.brz-metrics.path="../metrics"'
```

## Usage

Call `Server::bind(address, handler)` or
`Server::bind_with_authenticator(address, handler, authenticator)`. Both use
default limits and a server-owned arena with two 16 MiB chunks (32 MiB total).
Use the corresponding `_with_config` / `_and_config` entrypoint when setting
application policies such as CORS or validation error mapping.

`brz_http_server::Cors` reexports the shared `brz-http-cors` policy. Existing
`ServerConfig { cors: Some(policy), ..Default::default() }` configuration remains
available. Preflights are answered before authentication and handler dispatch,
without requiring an OPTIONS handler. Ordinary OPTIONS requests keep normal
dispatch. Response CORS fields are replaced according to the policy while
preserving existing Vary values and repeated unrelated response headers.
If an outer `brz-http-gateway` enables CORS, leave it disabled on the inner
server so the public boundary owns the policy.

Use `Response::without_cors()` for a response explicitly rendered outside the
application's normal CORS boundary, for example by an outer unhandled-exception
handler. It skips both access-control headers and Vary: Origin while preserving
the status, body, existing Vary and unrelated headers. Ordinary errors, including
business 500 responses, continue to use CORS. Preflights remain policy-owned.

The decision is local by default and adds no transport header. For a private
HTTP origin behind Breeze's gateway, set `ServerConfig::export_cors_policy` to
true and construct its matched `OriginService` with `with_response_cors()`.
This explicitly enables the reserved `x-breeze-response-cors: skip` response
metadata on that internal hop; the gateway consumes it before public delivery.
An in-memory response extension alone cannot cross a separate HTTP connection.
Keep export disabled on public servers, and enable gateway trust only for
controlled internal origins. Client request headers cannot choose this policy.

The shared policy is a pinned registry dependency; a sibling checkout is not
required to build or publish this package.

Defaults are a 15 second request timeout and an 8 MiB fixed-length request-body
limit. At most 64 MiB of request bodies may be retained across concurrent
handlers; set `ServerConfig::max_in_flight_request_body_bytes` when an upload
workload needs a different aggregate budget. Enable `api-log` to emit body-free positional access lines containing
method, raw target, status, millisecond latency, request length, response
length, client address, authenticated principal ID, and request ID to `breeze.api`, and
`slow-log` to emit requests taking at least 3 seconds, including a body excerpt
capped at 512 bytes, to `breeze.slow`.

An exported route may opt out of `api.log` while retaining metrics and slow
request logging with `api_log = false`, for example
`#[get("/health", access = public, api_log = false)]`.

The API line is positional and contains no key/value fields or body:

```text
2026-09-19 14:03:21 [API] GET /api/items?q=a 200 156ms 128 512 10.0.1.7,10.0.0.1 alice req-123
```

The request ID is read from the first `x-request-id` header. A missing or empty
request ID, an unavailable authenticated principal ID, and an unknown response
length are written as `-`. A request ID that is not UTF-8 is written as
`<invalid-request-id>`. An authenticator may expose a non-sensitive stable
principal identifier by overriding [`Authenticator::api_log_id`].

The client address field holds the whole `x-forwarded-for` chain the gateway
appends to, with ASCII whitespace removed so the positional line cannot shift.
It is not filtered down to a single hop, so the earlier entries stay readable
while triaging. When the header is absent or holds no address, the accepted TCP
peer is written instead, and a chain that is not UTF-8 is written as
`<invalid-client-ip>`.

The method and target fields hold a prefix: 16 and 128 bytes. A longer method
token or request target is malformed input already, so its tail is dropped
rather than paid for with a heap allocation on every request. Nothing marks the
cut, so read the target field as "the first 128 bytes of the raw target".

The request ID and client address fields are not truncated, because both are
short identifiers whose value would be lost by cutting them: a value past the
inline capacity of 62 bytes moves to the heap instead. The body excerpt on a
slow line is capped at 512 bytes the same way the method and target are.

Those capacities are a footprint decision, not an implementation detail: one
`Observation` is live on the stack for the whole of every connection, and its
size is asserted at compile time to stay within 1024 bytes.

Slow server lines use the positional form below. The request-body detail is
always the final field:

```text
2026-09-19 14:03:24 [SLOW] http-server POST /api/items 200 3102ms 128 512 127.0.0.1:50000 false {"name":"demo"}
```

Use `ServerConfig::new(arena)` when explicitly sharing an arena with other
Breeze SDKs. Each `EphemeralBytesArena`
contains two chunks and falls back to heap storage if both are live or a frame
is larger than one chunk. Use the same cloned arena in dependent Breeze SDKs
when their short-lived response/request frames should share the process-wide
budget.

## Download streams

An annotated function may return `impl Stream<Item = Result<Bytes, E>> + Send + 'static`
(`E: Display + Send + 'static`). The HTTP client's response byte stream can be
returned directly; it must own its upstream response. The runtime writes each
chunk as it becomes available and bounds read-ahead to one queued chunk.

Use `HttpResponse::new(stream)` for download metadata: `.status(status)`,
`.header(name, value)?`, and `.content_length(length)` when the exact upstream
length is known. Unknown lengths use HTTP/1.1 chunked encoding. Known lengths
are checked while writing; stream errors or mismatched lengths close the
connection. A write error, idle timeout, or cancelled connection drops the
upstream producer. HEAD and bodyless statuses do not poll the stream.

`brz_http_server::StatusCode` re-exports `http::StatusCode`. Return `(StatusCode, T)`
for an explicit status with a JSON value or stream. A plain business value
still receives status 200; redirects use `Redirect::found` (302) or
`Redirect::temporary` (307).

## Verification

```bash
cargo test
cargo test --features macros
cargo clippy --all-targets --all-features -- -D warnings
```

API 指标的完整名称由宏生成的 `concat!` 在编译时确定；注册时缓存指标句柄，请求处理时不拼接指标名称。

## Releases

CI runs formatting, Clippy, and tests. To publish, open **Actions → Publish → Run workflow** on `main`. Leave `retry_tag` empty to allocate the next `v0.0.x` tag. The workflow validates the code, commits the version, pushes the commit and tag atomically, and publishes to crates.io using the organization secret `CARGO_REGISTRY_TOKEN`.

If publication fails after the tag was pushed, rerun with that existing tag in `retry_tag`. A normal push or pull request does not publish. Historical tags retain their original version numbers; use new release tags for registry packages.

## License

Licensed under either [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

The workflow releases `brz-http-server-macros` before `brz-http-server` at the same version. It verifies the macro package before tagging, then verifies the main package after the macro becomes available in the registry. Retrying skips an uploaded package only when its checksum matches the locally packaged artifact.
