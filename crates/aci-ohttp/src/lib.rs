//! The service side of OHTTP E2EE (E2EE v3, `spec/ohttp-e2ee.md`): the gateway
//! key, the request inside a sealed message, the sealed response, and the
//! replay record.
//!
//! It holds no HTTP server, credential or policy. A service decides which
//! requests it admits and serves them itself.

mod key;
mod replay;
mod request;
mod response;

pub use key::{
    KeyDerivationError, OhttpGatewayKey, E2EE_VERSION_V3, OHTTP_ENC_LEN, OHTTP_KEY_ALGO,
    OHTTP_REQUEST_HEADER_LEN,
};
pub use replay::{replay_id, OhttpReplayRecord};
pub use request::{has_e2ee_headers, inner_request, normalize_host_domain, single_value};
pub use response::{
    open_chunked, sealed_chunks, sealed_pieces, sealed_whole, ChunkSealer, OpenError, Piece,
    ResponseBody,
};

/// Where the gateway serves requests and its key configurations (RFC 9540).
pub const OHTTP_GATEWAY_PATH: &str = "/.well-known/ohttp-gateway";

pub const CHUNKED_REQUEST: &str = "message/ohttp-chunked-req";
pub const CHUNKED_RESPONSE: &str = "message/ohttp-chunked-res";
pub const REQUEST: &str = "message/ohttp-req";
pub const RESPONSE: &str = "message/ohttp-res";
pub const KEYS: &str = "application/ohttp-keys";

/// Fields that describe one connection, not the message (RFC 9110 §7.6.1).
const CONNECTION_FIELDS: [&str; 6] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "transfer-encoding",
    "upgrade",
];
