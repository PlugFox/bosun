//! The static files and fallback document of the local board listener.

use std::path::PathBuf;

use hyper::{Method, StatusCode, header};

use super::{Reply, method_not_allowed, refused, reply};

const HTML: &str = "text/html; charset=utf-8";
const SHELL: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
                     <title>Bosun</title><body><main id=\"app\"></main></body></html>";
const SHELL_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
                            connect-src 'self'; frame-ancestors 'none'; base-uri 'none'";

struct Asset {
    name: &'static str,
    content_type: &'static str,
    bytes: &'static [u8],
}

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

pub(super) struct Bundle {
    files: &'static [Asset],
    source: PathBuf,
}

impl Bundle {
    pub(super) fn built() -> Self {
        Self {
            files: BUILT,
            source: PathBuf::from(DIST),
        }
    }

    pub(super) fn serve(&self, method: &Method, path: &str) -> Reply {
        let name = if path == "/" {
            "index.html"
        } else {
            path.strip_prefix('/').unwrap_or_default()
        };
        let asset = self.files.iter().find(|asset| asset.name == name);
        if asset.is_none() && path != "/" {
            return refused(StatusCode::NOT_FOUND);
        }
        if method != Method::GET {
            return method_not_allowed("GET");
        }
        let Some(asset) = asset else {
            return reply(StatusCode::OK, HTML, SHELL);
        };
        // Mutant (`mutant_board_web_wrong_content_type`): use the HTML type for JavaScript.
        let content_type = if bosun_mutant::mutant!("mutant_board_web_wrong_content_type")
            && asset.content_type.starts_with("text/javascript")
        {
            HTML
        } else {
            asset.content_type
        };
        // Mutant (`mutant_board_web_assets_not_embedded`): read from the build tree at runtime.
        let mut response = if bosun_mutant::mutant!("mutant_board_web_assets_not_embedded") {
            match std::fs::read(self.source.join(asset.name)) {
                Ok(bytes) => reply(StatusCode::OK, content_type, bytes),
                Err(_) => return refused(StatusCode::NOT_FOUND),
            }
        } else {
            reply(StatusCode::OK, content_type, asset.bytes)
        };
        if asset.name == "index.html" {
            response.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                header::HeaderValue::from_static(SHELL_POLICY),
            );
        }
        response
    }
}

#[cfg(test)]
impl Bundle {
    pub(super) fn empty() -> Self {
        Self {
            files: &[],
            source: PathBuf::new(),
        }
    }

    pub(super) fn fixture(source: PathBuf) -> Self {
        let files = include!(concat!(env!("OUT_DIR"), "/web_fixture.rs"));
        for asset in files {
            let path = source.join(asset.name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, asset.bytes).unwrap();
        }
        Self { files, source }
    }
}
