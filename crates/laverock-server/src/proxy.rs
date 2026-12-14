//! Discover the operating system's proxy settings.
//!
//! Laverock's default download mode is "follow the system", the same proxy
//! the user's browser uses. An exported `HTTPS_PROXY`/`ALL_PROXY` wins
//! (that is what most terminals, CI and Linux desktops use); otherwise we
//! read the platform's own store:
//!
//! - macOS: `scutil --proxy`
//! - Windows: the Internet Settings registry keys used by WinINET
//! - other platforms: environment only
//!
//! The same store names the proxies to bypass. PAC scripts are not
//! evaluated; if one is configured the user can pick "手动指定" and type
//! the proxy directly.

#[cfg(any(target_os = "macos", windows))]
use laverock_core::hide_console;
#[cfg(any(target_os = "macos", windows))]
use std::process::Command;

/// Environment variable (either case) that specifies a proxy, in
/// precedence order.
const ENV_KEYS: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// What the operating system says about proxying.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovery {
    /// Proxy URL (`scheme://host:port`), or `None` for a direct connection.
    pub proxy: Option<String>,
    /// Hosts and domains that should still connect directly, in the
    /// platform's spelling.
    pub bypass: Vec<String>,
}

/// Proxy for the current user, or `None` for a direct connection.
pub fn system() -> Option<String> {
    discover().proxy
}

/// The system's proxy and bypass list.
pub fn discover() -> Discovery {
    if let Some(proxy) = from_env() {
        return Discovery {
            proxy: Some(proxy),
            // A `NO_PROXY` exported in the environment is merged into the
            // scripts' own `NO_PROXY` by the settings.
            bypass: Vec::new(),
        };
    }
    platform()
}

/// Proxy explicitly exported in the environment, if any.
pub fn from_env() -> Option<String> {
    for key in ENV_KEYS {
        if let Some(value) = std::env::var_os(key) {
            let value = value.to_string_lossy();
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn platform() -> Discovery {
    let mut cmd = Command::new("scutil");
    cmd.arg("--proxy");
    hide_console(&mut cmd);
    let output = match cmd.output() {
        Ok(output) if output.status.success() => output,
        _ => return Discovery::default(),
    };
    parse_scutil(&String::from_utf8_lossy(&output.stdout))
}

#[cfg(target_os = "macos")]
fn parse_scutil(text: &str) -> Discovery {
    let mut values = std::collections::HashMap::new();
    // The bypass list is an array whose members are printed as `0 : host`.
    let mut exceptions = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        // Entries are `Key : Value`; array members look like `0 : host`.
        let Some((key, value)) = line.split_once(" : ") else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        if key.chars().all(|c| c.is_ascii_digit()) {
            exceptions.push(value.trim().to_string());
            continue;
        }
        values.insert(key, value.trim());
    }

    let enabled = |key: &str| values.get(key).is_some_and(|v| *v == "1");
    let endpoint = |host: &str, port: &str| {
        let host = values.get(host)?;
        Some(match values.get(port) {
            Some(port) => format!("{host}:{port}"),
            None => (*host).to_string(),
        })
    };

    let proxy = if enabled("HTTPSEnable") {
        endpoint("HTTPSProxy", "HTTPSPort").map(|addr| format!("http://{addr}"))
    } else {
        None
    }
    .or_else(|| {
        enabled("HTTPEnable")
            .then(|| endpoint("HTTPProxy", "HTTPPort").map(|addr| format!("http://{addr}")))
            .flatten()
    })
    .or_else(|| {
        enabled("SOCKSEnable")
            .then(|| endpoint("SOCKSProxy", "SOCKSPort").map(|addr| format!("socks5h://{addr}")))
            .flatten()
    });

    Discovery {
        proxy,
        bypass: exceptions,
    }
}

#[cfg(windows)]
fn platform() -> Discovery {
    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let enabled = reg_query(KEY, "ProxyEnable");
    if !enabled.is_some_and(|value| value.trim() == "0x1") {
        return Discovery::default();
    }
    let Some(server) = reg_query(KEY, "ProxyServer") else {
        return Discovery::default();
    };
    Discovery {
        proxy: parse_windows_proxy(server.trim()),
        bypass: reg_query(KEY, "ProxyOverride")
            .map(|raw| parse_proxy_override(&raw))
            .unwrap_or_default(),
    }
}

/// A WinINET `ProxyServer` value: either `host:port` for every protocol,
/// or `http=host:port;https=host:port;socks=host:port`.
///
/// The scheme decides the proxy type. `https=` is still an HTTP CONNECT
/// proxy; `socks=` is a SOCKS5 proxy, and it must not be flattened into
/// `http://`, or curl and ureq would speak HTTP to a SOCKS port.
#[cfg(any(windows, test))]
fn parse_windows_proxy(server: &str) -> Option<String> {
    let server = server.trim();
    if server.is_empty() {
        return None;
    }
    if !server.contains('=') {
        return Some(with_scheme("http://", server));
    }
    let mut https = None;
    let mut http = None;
    let mut socks = None;
    for part in server.split(';') {
        let Some((scheme, addr)) = part.split_once('=') else {
            continue;
        };
        let addr = addr.trim();
        if addr.is_empty() {
            continue;
        }
        match scheme.trim().to_ascii_lowercase().as_str() {
            "https" => https = Some(with_scheme("http://", addr)),
            "http" => http = Some(with_scheme("http://", addr)),
            "socks" | "socks4" | "socks5" => socks = Some(with_scheme("socks5h://", addr)),
            _ => {}
        }
    }
    https.or(http).or(socks)
}

/// Prefix `addr` unless it already carries a scheme.
#[cfg(any(windows, test))]
fn with_scheme(scheme: &str, addr: &str) -> String {
    if addr.contains("://") {
        addr.to_string()
    } else {
        format!("{scheme}{addr}")
    }
}

/// A WinINET `ProxyOverride` value (`<local>;*.corp.example;10.*`).
///
/// `<local>` means "names without a dot"; the loopback entries the
/// download environment already bypasses cover the common case, so it is
/// dropped. `*.example.com` becomes `.example.com`, the suffix spelling
/// curl understands.
#[cfg(any(windows, test))]
fn parse_proxy_override(raw: &str) -> Vec<String> {
    raw.split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty() && !entry.eq_ignore_ascii_case("<local>"))
        .map(|entry| match entry.strip_prefix("*.") {
            Some(rest) => format!(".{rest}"),
            None => entry.to_string(),
        })
        .collect()
}

#[cfg(windows)]
fn reg_query(key: &str, name: &str) -> Option<String> {
    let mut cmd = Command::new("reg");
    cmd.args(["query", key, "/v", name]);
    hide_console(&mut cmd);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // `    ProxyServer    REG_SZ    127.0.0.1:7890`
    text.lines()
        .find(|line| line.contains(name))
        .map(|line| {
            line.split_whitespace()
                .skip(2)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform() -> Discovery {
    Discovery::default()
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::parse_scutil;

    #[test]
    fn prefers_https_proxy() {
        let text = "<dictionary> {
  HTTPEnable : 1
  HTTPPort : 10808
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 10809
  HTTPSProxy : 127.0.0.1
  ExceptionsList : <array> {
    0 : localhost
    1 : 127.0.0.0/8
  }
  SOCKSEnable : 1
  SOCKSPort : 10808
  SOCKSProxy : 127.0.0.1
}";
        let found = parse_scutil(text);
        assert_eq!(found.proxy.as_deref(), Some("http://127.0.0.1:10809"));
        assert_eq!(found.bypass, ["localhost", "127.0.0.0/8"]);
    }

    #[test]
    fn falls_back_to_socks() {
        let text = "<dictionary> {
  HTTPEnable : 0
  HTTPSEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 7890
  SOCKSProxy : 127.0.0.1
}";
        assert_eq!(
            parse_scutil(text).proxy.as_deref(),
            Some("socks5h://127.0.0.1:7890")
        );
    }

    #[test]
    fn no_proxy_configured() {
        let text = "<dictionary> {\n  HTTPEnable : 0\n  HTTPSEnable : 0\n  SOCKSEnable : 0\n}";
        assert_eq!(parse_scutil(text), Default::default());
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_proxy_override, parse_windows_proxy};

    #[test]
    fn windows_proxy_schemes_are_preserved() {
        assert_eq!(
            parse_windows_proxy("127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(
            parse_windows_proxy("socks=127.0.0.1:1080").as_deref(),
            Some("socks5h://127.0.0.1:1080")
        );
        assert_eq!(
            parse_windows_proxy("http=10.0.0.5:3128;socks=10.0.0.5:1080").as_deref(),
            Some("http://10.0.0.5:3128")
        );
        assert_eq!(
            parse_windows_proxy("https=proxy.corp:8080;socks=proxy.corp:1080").as_deref(),
            Some("http://proxy.corp:8080")
        );
        assert_eq!(
            parse_windows_proxy("socks5=proxy.corp:1080").as_deref(),
            Some("socks5h://proxy.corp:1080")
        );
        // A scheme already present (some tools write URLs here) is kept.
        assert_eq!(
            parse_windows_proxy("http=http://proxy.corp:8080").as_deref(),
            Some("http://proxy.corp:8080")
        );
        assert_eq!(parse_windows_proxy(""), None);
    }

    #[test]
    fn windows_bypass_entries_are_normalized() {
        assert_eq!(
            parse_proxy_override("<local>; *.corp.example ;10.0.0.0/8;intranet"),
            [".corp.example", "10.0.0.0/8", "intranet"]
        );
        assert!(parse_proxy_override("  ").is_empty());
    }
}
