//! The servers a device sends its account and VM credentials to (the SDK's
//! `server_hosts.py`).
//!
//! Pairing names them (`api_url`, `api_url_v2` and `noise_host`), so only the ones the Muse
//! app sends are taken, exactly as it sends them: another name under the same domains is not
//! Muse's API or its Noise ingress. Nothing given means the default, and always passes.

/// An API base: the origin alone, since API paths are appended to it.
const API_URLS: [&str; 2] = [
    crate::api::API_BASE,        // api_url_v2, and the default
    "https://hatch-api.meta.ai", // api_url, which only older firmware reads
];
/// The Noise host: a bare hostname, dialled on port 443.
pub const NOISE_HOST: &str = "hatch.metaaivm.com";

/// Whether `url` may be used as the Muse API's base.
pub fn api_allowed(url: &str) -> bool {
    url.is_empty() || API_URLS.contains(&url)
}

/// Whether `host` may be dialled for the Noise session.
pub fn noise_allowed(host: &str) -> bool {
    host.is_empty() || host == NOISE_HOST
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_the_app_names_are_taken_and_only_as_it_names_them() {
        for url in ["", "https://api.muse.ai", "https://hatch-api.meta.ai"] {
            assert!(api_allowed(url), "{url}");
        }
        // From the SDK's own list of what to refuse.
        for url in [
            "http://api.muse.ai",
            "HTTPS://api.muse.ai",
            "https://API.MUSE.AI",
            "api.muse.ai",
            "https://api.muse.ai/",
            "https://api.muse.ai/hatch",
            "https://api.muse.ai?x=1",
            "https://api.muse.ai.",
            "https://api.muse.ai:443",
            "https://user@api.muse.ai",
            "https://api.muse.ai@evil.example",
            "https://api.muse.ai.evil.example",
            "https://evil.api.muse.ai",
            "https://muse.ai",
            "https://evil.meta.ai",
            "https://hatch.metaaivm.com",
            " https://api.muse.ai",
            "https://api.muse.ai ",
            "https://api.muse.ai\r\nX-Injected: 1",
        ] {
            assert!(!api_allowed(url), "{url:?}");
        }
        for host in ["", "hatch.metaaivm.com"] {
            assert!(noise_allowed(host), "{host}");
        }
        for host in [
            "metaaivm.com",
            "evil.hatch.metaaivm.com",
            "hatch.metaaivm.com.evil.com",
            "vm-1.metaaivm.com",
            "HATCH.METAAIVM.COM",
            "hatch.metaaivm.com.",
            "hatch.metaaivm.com:443",
            "user@hatch.metaaivm.com",
            "https://hatch.metaaivm.com",
            "hatch.metaaivm.com/v1/noise",
            " hatch.metaaivm.com",
            "api.muse.ai",
            "evil.example",
        ] {
            assert!(!noise_allowed(host), "{host:?}");
        }
    }
}
