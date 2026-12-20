mod html;
mod policy;

#[cfg(test)]
mod tests;

use super::RgbaImage;

pub use html::parse_link_metadata;
pub use policy::{
    classify_link_preview_scope, extract_host_lowercase, is_public_ip, parse_https_url_parts,
    resolve_https_url,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkPreviewScope {
    FullPage,
    HostFaviconOnly,
    Blocked,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedLinkMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image_url: Option<String>,
    pub icon_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkPreviewData {
    pub host: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub og_image: Option<RgbaImage>,
    pub favicon: Option<RgbaImage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpsUrlParts {
    pub host: String,
    pub port: u16,
    pub path_and_query: String,
}
