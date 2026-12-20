#![forbid(unsafe_code)]

pub mod config;
pub mod domain;
pub mod error;
pub mod ports;
pub mod services;

pub use domain::{
    LinkPreviewData, LinkPreviewScope, ParsedLinkMeta, classify_link_preview_scope,
    extract_host_lowercase, is_public_ip, parse_link_metadata, resolve_https_url,
};
pub use error::CoreError;
