//! A bounded HTTP/1.1 server for short-lived Breeze request/response frames.
//!
//! The server receives each request into one connection buffer, parses its
//! request line, headers, and fixed-length body as borrowed slices, and calls
//! the handler before that buffer is reused. A handler writes an owned response
//! body into [`EphemeralBytesArena`]; the server writes the HTTP head and that
//! body as separate socket buffers without concatenating or copying the body.
//!
//! This is deliberately a small HTTP/1.1 runtime, rather than a general web
//! framework. Chunked request bodies and HTTP/2 are outside the current contract.
//! API methods may return an owned byte stream for finite downloads.

#![cfg_attr(feature = "macros", doc = include_str!("../docs/function-api.md"))]

// Let generated macro paths resolve both inside this crate and in doctests.
#[cfg(feature = "macros")]
extern crate self as brz_http_server;

mod api_metrics;
mod auth;
mod body;
mod cors;
mod error;
mod extract;
mod filter;
mod json;
mod params;
#[cfg(feature = "macros")]
mod registry;
mod rejection;
mod reply;
mod request;
mod response;
mod route;
mod router;
mod server;
mod stream;
mod upgrade;

#[cfg(feature = "hyper")]
pub mod hyper;

#[doc(hidden)]
pub use api_metrics::ApiMetrics;

pub use auth::{AuthFailure, AuthRequest, Authenticator, NoAuthenticator};
pub use body::{Body, BodyError, Form, Multipart, Upload};
pub use brz_ctx::{Context, ContextBinding};
pub use brz_ds::{EphemeralBytes, EphemeralBytesArena, EphemeralBytesMut};
pub use brz_http_cors::ResponseCors;
pub use bytes::Bytes;
pub use cors::Cors;
pub use error::{Error, Result};
pub use extract::{ExtractError, FromHeader, FromPath, FromQuery};
pub use filter::{FilterDecision, Filtered, HandlerExt, HttpFilter};
pub use futures_util::Stream;
pub use json::{ApiError, ApiResult, IntoHttpError};
pub use params::Query;
pub use rejection::{Rejection, RejectionHandler, RejectionKind};
pub use reply::{Binary, Html, HttpResponse, IntoHttpResponse, Redirect, Text};
pub use request::{Header, Request};
pub use response::{HeaderBlock, HeaderBlockError, Response, ResponseBody, StatusCode};
pub use router::Router;
pub use server::{Handler, RequestContextFactory, Server, ServerConfig};
pub use stream::ResponseStream;
pub use upgrade::{Upgrade, UpgradeError, Upgraded};

#[cfg(feature = "macros")]
pub use http_server_macros::{delete, get, handlers, head, options, patch, post, put, registry};

#[cfg(feature = "macros")]
pub use registry::RegistryError;

/// Implementation details used by function API generated code.
#[doc(hidden)]
pub mod __private {
    pub use crate::auth::{authenticate_optional, authenticate_required};
    pub use crate::body::{form, multipart};
    pub use crate::extract::{
        header_optional, header_required, path, query_many, query_optional, query_required,
    };
    pub use crate::json::is_json_content_type;
    pub use crate::json::{json_body, json_response, json_result_response};
    pub use crate::params::{QueryParams, query_object};
    #[cfg(feature = "macros")]
    pub use crate::registry::{ApiRegistration, collect};
    pub use crate::reply::kind;
    pub use crate::reply::{response, result_response};
    pub use crate::route::{DecodedRouteMatch, RouteMatch, match_route};
    pub use crate::router::unmatched;
    pub use crate::router::{PreparedRoute, RouteDescriptor, RouteProgram};
    #[cfg(feature = "macros")]
    pub use inventory;
}
