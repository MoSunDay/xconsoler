//! Zero-dependency HTTP/HTTPS/JSON/bearer-auth transport helpers shared by
//! ASR and TTS clients.

pub mod auth;
pub mod chunked;
mod conn_pool;
pub mod http;
pub mod http_raw;
pub mod http_stream;
pub mod https;
pub mod https_cmd;
pub mod json;
