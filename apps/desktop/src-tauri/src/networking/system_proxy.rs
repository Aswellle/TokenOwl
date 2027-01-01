//! What "the system proxy" means on this machine right now.
//!
//! The HTTP library's own system detection reads only part of what Windows
//! offers, and reads it once per client: environment variables and the manual
//! proxy in Internet Settings. An automatic configuration script (PAC) — what
//! proxy tools such as Clash Verge switch on by default — is ignored, so "use
//! the system proxy" quietly went direct, and changing the setting took effect
//! only after a restart.
//!
//! On Windows the application therefore resolves the system proxy itself, in
//! the order Windows uses: environment variables first (as curl does), then the
//! setup script, then the manual proxy. The script is never executed — it is
//! untrusted JavaScript fetched over the network — so its string literals are
//! read instead, and its proxy is used only when every proxy it can name is the
//! same server; anything else is reported, not guessed. Whatever a system
//! proxy says, a machine's own loopback services are never sent through it.
//!
//! The resolved [`SystemProxy`] is shared through [`super::ProxyState`], and the
//! system client is rebuilt whenever it changes, so a settings change applies
//! to the next request.

use serde::Serialize;
use std::fmt;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};
use url::Url;

/// Largest configuration script that is read whole.
const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
/// How long a downloaded configuration script is reused before it is read
/// again. A script changes far less often than the settings naming it.
const SCRIPT_TTL: Duration = Duration::from_secs(300);
const SCRIPT_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(5);

/// Where a resolved system proxy came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemProxySource {
    /// `HTTP_PROXY`-style variables in the process environment.
    Environment,
    /// The manual proxy in Windows Internet Settings.
    Static,
    /// An automatic configuration script naming a single proxy server.
    AutoConfig,
}

/// Why the system route is direct although the system names a proxy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemProxyNote {
    /// The configuration script could not be read.
    ScriptUnreachable,
    /// The script names several servers or assembles its answer in code.
    ScriptUnresolved,
}

/// The system proxy as resolved at one moment: which server carries `http:`
/// and `https:` requests, what bypasses it, and where the answer came from.
/// It is shared between every adapter, so a change produces a new value rather
/// than mutating this one.
#[derive(Clone, PartialEq, Eq)]
pub struct SystemProxy {
    http: Option<Url>,
    https: Option<Url>,
    bypass: BypassList,
    source: SystemProxySource,
}

impl fmt::Debug for SystemProxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SystemProxy")
            .field("http", &self.http.as_ref().map(endpoint))
            .field("https", &self.https.as_ref().map(endpoint))
            .field("bypass", &self.bypass)
            .field("source", &self.source)
            .finish()
    }
}

impl SystemProxy {
    pub fn new(
        http: Option<Url>,
        https: Option<Url>,
        bypass: BypassList,
        source: SystemProxySource,
    ) -> Self {
        Self {
            http,
            https,
            bypass,
            source,
        }
    }

    /// The proxy a request to `url` leaves through; `None` goes direct.
    pub fn intercept(&self, url: &Url) -> Option<Url> {
        if self.bypass.matches(url.host_str()?) {
            return None;
        }
        match url.scheme() {
            "http" => self.http.clone(),
            "https" => self.https.clone(),
            _ => None,
        }
    }

    /// The same answer without the userinfo an environment variable carries.
    pub fn view(&self) -> SystemProxyView {
        SystemProxyView {
            resolved: false,
            active: true,
            source: Some(self.source),
            http_endpoint: self.http.as_ref().map(endpoint),
            https_endpoint: self.https.as_ref().map(endpoint),
            bypass_rules: self.bypass.len(),
            note: None,
        }
    }
}

/// The system proxy as the settings page may show it: sources and endpoints
/// only, never credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyView {
    /// Whether the application resolved the system proxy itself, as it does
    /// on Windows. `false` elsewhere, where the HTTP library's own platform
    /// detection is in charge and nothing here describes the system route.
    pub resolved: bool,
    /// Whether the system route currently leaves through a proxy.
    pub active: bool,
    pub source: Option<SystemProxySource>,
    /// `scheme://host:port` carrying `http:` requests.
    pub http_endpoint: Option<String>,
    /// `scheme://host:port` carrying `https:` requests.
    pub https_endpoint: Option<String>,
    /// Bypass rules read from the system, beyond loopback.
    pub bypass_rules: usize,
    pub note: Option<SystemProxyNote>,
}

impl SystemProxyView {
    /// The system route is direct. `source` is set when something named
    /// asked for a direct connection; `note` when a proxy could not be used.
    pub fn inactive(source: Option<SystemProxySource>, note: Option<SystemProxyNote>) -> Self {
        Self {
            resolved: false,
            active: false,
            source,
            http_endpoint: None,
            https_endpoint: None,
            bypass_rules: 0,
            note,
        }
    }
}

/// What resolving the system proxy concluded.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Resolution {
    pub proxy: Option<SystemProxy>,
    pub source: Option<SystemProxySource>,
    pub note: Option<SystemProxyNote>,
}

impl Resolution {
    /// The settings page's view of this resolution.
    pub fn view(&self) -> SystemProxyView {
        match &self.proxy {
            Some(proxy) => proxy.view(),
            None => SystemProxyView::inactive(self.source, self.note),
        }
    }
}

/// `scheme://host:port` of a proxy URL, without any userinfo.
fn endpoint(url: &Url) -> String {
    let mut text = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port_or_known_default() {
        text.push(':');
        text.push_str(&port.to_string());
    }
    text
}

// ---------- proxy addresses as Windows and scripts write them ----------

/// The protocol a proxy speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    /// An HTTP proxy, which tunnels `https:` requests with `CONNECT`.
    Http,
    /// An HTTP proxy reached over TLS.
    Https,
    Socks5,
}

impl ProxyKind {
    fn scheme(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Https => "https",
            Self::Socks5 => "socks5",
        }
    }

    /// The port assumed when a setting names none, as Windows does.
    fn default_port(self) -> u16 {
        match self {
            Self::Socks5 => 1080,
            Self::Http | Self::Https => 80,
        }
    }
}

/// Builds the proxy URL for a `host[:port]` value, the form every Windows
/// setting and script directive uses. A scheme may precede it and overrides
/// `default_kind`. Anything with a path, userinfo, or whitespace is refused:
/// the text comes from a system setting, and only an address is taken from it.
pub fn proxy_url(default_kind: ProxyKind, text: &str) -> Option<Url> {
    let text = text.trim();
    let (kind, address) = match text.split_once("://") {
        Some((scheme, address)) => (
            match scheme.to_ascii_lowercase().as_str() {
                "http" => ProxyKind::Http,
                "https" => ProxyKind::Https,
                "socks" | "socks5" | "socks5h" => ProxyKind::Socks5,
                _ => return None,
            },
            address.trim(),
        ),
        None => (default_kind, text),
    };
    if address.is_empty() || address.chars().any(char::is_whitespace) {
        return None;
    }
    let (host, port) = split_host_port(address)?;
    if !host.chars().all(|character| {
        character.is_ascii_alphanumeric()
            || matches!(character, '.' | '-' | '_' | '[' | ']' | ':' | '%')
    }) {
        return None;
    }
    let mut url = Url::parse(&format!("{}://{host}", kind.scheme())).ok()?;
    url.set_port(Some(port.unwrap_or_else(|| kind.default_port())))
        .ok()?;
    Some(url)
}

/// Splits `host[:port]`, bracketing a bare IPv6 address as URLs need.
fn split_host_port(address: &str) -> Option<(String, Option<u16>)> {
    if address.starts_with('[') {
        let close = address.find(']')?;
        let port = match address[close + 1..].strip_prefix(':') {
            Some(digits) => Some(digits.parse().ok()?),
            None if address.len() == close + 1 => None,
            None => return None,
        };
        return Some((address[..=close].to_owned(), port));
    }
    if address.matches(':').count() > 1 {
        return Some((format!("[{address}]"), None));
    }
    match address.split_once(':') {
        Some((host, digits)) => Some((host.to_owned(), Some(digits.parse().ok()?))),
        None => Some((address.to_owned(), None)),
    }
}

/// A `ProxyServer` value from Internet Settings. It names either one proxy for
/// every protocol or one per protocol; a protocol it does not name goes direct.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServerAssignment {
    pub http: Option<Url>,
    pub https: Option<Url>,
    /// A `socks=` entry serves both schemes.
    pub socks: Option<Url>,
}

/// Reads a `ProxyServer` value: one `host[:port]` for everything, or
/// `http=…;https=…;socks=…` entries. An entry that is not an address is
/// dropped rather than guessed at.
pub fn parse_proxy_server(value: &str) -> ServerAssignment {
    let entries: Vec<&str> = value
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();
    let Some(first) = entries.first().copied() else {
        return ServerAssignment::default();
    };
    if !entries.iter().any(|entry| entry.contains('=')) {
        let url = proxy_url(ProxyKind::Http, first);
        return ServerAssignment {
            http: url.clone(),
            https: url,
            socks: None,
        };
    }
    let mut assignment = ServerAssignment::default();
    for entry in entries {
        let Some((protocol, target)) = entry.split_once('=') else {
            continue;
        };
        // `https=` names the proxy for https requests. That proxy speaks HTTP
        // itself unless the value says otherwise with a scheme of its own.
        match protocol.trim().to_ascii_lowercase().as_str() {
            "http" => assignment.http = proxy_url(ProxyKind::Http, target),
            "https" => assignment.https = proxy_url(ProxyKind::Http, target),
            "socks" => assignment.socks = proxy_url(ProxyKind::Socks5, target),
            _ => {}
        }
    }
    assignment
}

// ---------- what bypasses the proxy ----------

/// Hosts that reach their destination directly instead of through the system
/// proxy. It merges the two syntaxes in use — Windows' `ProxyOverride` and the
/// `NO_PROXY` list curl defines — and always keeps a machine's own services
/// off the proxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BypassList {
    rules: Vec<BypassRule>,
    everything: bool,
    local_names: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum BypassRule {
    /// A Windows pattern in which `*` and `?` stand for any text.
    Pattern(String),
    /// A `NO_PROXY` domain, matched at a label boundary.
    Domain(String),
    Address(IpAddr),
    Network(IpNetwork),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IpNetwork {
    address: IpAddr,
    prefix: u8,
}

impl IpNetwork {
    fn parse(text: &str) -> Option<Self> {
        let (address, prefix) = text.split_once('/')?;
        let address = address.parse::<IpAddr>().ok()?;
        let prefix = prefix.parse::<u8>().ok()?;
        let limit = if address.is_ipv4() { 32 } else { 128 };
        (prefix <= limit).then_some(Self { address, prefix })
    }

    fn contains(self, address: IpAddr) -> bool {
        match (self.address, address) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                mask_v4(network.to_bits(), self.prefix) == mask_v4(address.to_bits(), self.prefix)
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                mask_v6(network.to_bits(), self.prefix) == mask_v6(address.to_bits(), self.prefix)
            }
            _ => false,
        }
    }
}

fn mask_v4(bits: u32, prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        bits & (u32::MAX << (32 - u32::from(prefix)))
    }
}

fn mask_v6(bits: u128, prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        bits & (u128::MAX << (128 - u32::from(prefix)))
    }
}

impl BypassList {
    pub fn len(&self) -> usize {
        self.rules.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    /// Whether a request to `host` goes direct. Loopback always does: no
    /// sensible setup sends a machine's own services through a proxy, and
    /// browsers keep them off a script's reach too.
    pub fn matches(&self, host: &str) -> bool {
        let Some(host) = unbracket(host) else {
            return false;
        };
        if is_loopback(host) || self.everything {
            return true;
        }
        if self.local_names && !host.contains('.') && host.parse::<IpAddr>().is_err() {
            return true;
        }
        let address = host.parse::<IpAddr>().ok();
        self.rules.iter().any(|rule| rule.matches(host, address))
    }
}

impl BypassRule {
    fn matches(&self, host: &str, address: Option<IpAddr>) -> bool {
        match self {
            Self::Pattern(pattern) => wildcard_match(pattern, host),
            Self::Domain(domain) => {
                host == domain.as_str()
                    || host
                        .strip_suffix(domain.as_str())
                        .is_some_and(|head| head.ends_with('.'))
            }
            Self::Address(expected) => address == Some(*expected),
            Self::Network(network) => address.is_some_and(|address| network.contains(address)),
        }
    }
}

/// A bracketed host as URLs spell IPv6 ones, without the brackets. `None`
/// for anything else that starts with a bracket: malformed, so not matched.
fn unbracket(host: &str) -> Option<&str> {
    if host.starts_with('[') {
        let inner = host.strip_prefix('[')?;
        inner.strip_suffix(']')
    } else {
        Some(host)
    }
}

fn is_loopback(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => address.is_loopback(),
        Ok(IpAddr::V6(address)) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|mapped| mapped.is_loopback())
        }
        Err(_) => false,
    }
}

/// Windows-style pattern match: `*` is any run of characters, `?` is one.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut pattern_at, mut text_at) = (0, 0);
    let mut star: Option<usize> = None;
    let mut resume = 0;
    while text_at < text.len() {
        if pattern_at < pattern.len()
            && (pattern[pattern_at] == '?' || pattern[pattern_at] == text[text_at])
        {
            pattern_at += 1;
            text_at += 1;
        } else if pattern_at < pattern.len() && pattern[pattern_at] == '*' {
            star = Some(pattern_at);
            pattern_at += 1;
            resume = text_at;
        } else if let Some(position) = star {
            pattern_at = position + 1;
            resume += 1;
            text_at = resume;
        } else {
            return false;
        }
    }
    pattern[pattern_at..]
        .iter()
        .all(|character| *character == '*')
}

/// Reads a `ProxyOverride` value: `;`-separated host patterns, `<local>` for
/// names without a dot, and a lone `*` for everything.
pub fn parse_proxy_override(value: &str) -> BypassList {
    let mut list = BypassList::default();
    for entry in value
        .split(';')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let entry = entry.to_ascii_lowercase();
        match entry.as_str() {
            "<local>" => list.local_names = true,
            "*" => list.everything = true,
            _ => list.rules.extend(override_rules(&entry)),
        }
    }
    list
}

fn override_rules(entry: &str) -> Vec<BypassRule> {
    if let Ok(address) = entry.parse::<IpAddr>() {
        return vec![BypassRule::Address(address)];
    }
    if let Some(network) = IpNetwork::parse(entry).or_else(|| ipv4_wildcard_network(entry)) {
        return vec![BypassRule::Network(network)];
    }
    if let Some(bare) = entry.strip_prefix("*.") {
        // Proxy tools list `*.example.com` for a whole domain; the bare
        // domain belongs to it, and browsers read the rule that way too.
        return vec![
            BypassRule::Pattern(entry.to_owned()),
            BypassRule::Pattern(bare.to_owned()),
        ];
    }
    vec![BypassRule::Pattern(entry.to_owned())]
}

/// `192.168.*` and its cousins name an address range, not a text pattern:
/// read as a pattern, `192.168.*` would also bypass a host that merely
/// starts that way. The first `*` fixes the prefix length; the rest must be
/// `*` too.
fn ipv4_wildcard_network(pattern: &str) -> Option<IpNetwork> {
    let parts: Vec<&str> = pattern.split('.').collect();
    let wildcard = parts.iter().position(|part| *part == "*")?;
    if wildcard == 0 || wildcard > 3 || parts[wildcard..].iter().any(|part| *part != "*") {
        return None;
    }
    let mut octets = [0u8; 4];
    for (index, part) in parts[..wildcard].iter().enumerate() {
        octets[index] = part.parse().ok()?;
    }
    let [a, b, c, d] = octets;
    Some(IpNetwork {
        address: IpAddr::V4(Ipv4Addr::new(a, b, c, d)),
        prefix: u8::try_from(wildcard * 8).ok()?,
    })
}

/// Reads a `NO_PROXY` value the way curl does: comma-separated hosts, domains
/// (a leading dot is optional), addresses, and networks.
pub fn parse_no_proxy(value: &str) -> BypassList {
    let mut list = BypassList::default();
    for entry in value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
    {
        let entry = entry.to_ascii_lowercase();
        if entry == "*" {
            list.everything = true;
            continue;
        }
        let Some(host) = strip_port(&entry) else {
            continue;
        };
        if let Ok(address) = host.parse::<IpAddr>() {
            list.rules.push(BypassRule::Address(address));
        } else if let Some(network) = IpNetwork::parse(host) {
            list.rules.push(BypassRule::Network(network));
        } else if let Some(domain) = domain(host) {
            list.rules.push(BypassRule::Domain(domain.to_owned()));
        }
    }
    list
}

/// `host` without the port a `NO_PROXY` entry may end with. Bypassing is
/// decided per host, so a port-specific entry widens to the whole host.
fn strip_port(entry: &str) -> Option<&str> {
    if let Some(inner) = entry.strip_prefix('[') {
        return inner.split_once(']').map(|(address, _)| address);
    }
    match entry.split_once(':') {
        Some((host, digits))
            if digits.chars().all(|digit| digit.is_ascii_digit()) && !digits.is_empty() =>
        {
            Some(host)
        }
        _ => Some(entry),
    }
}

/// The domain an entry names, if it is one.
fn domain(host: &str) -> Option<&str> {
    let domain = host.strip_prefix('.').unwrap_or(host);
    (!domain.is_empty()
        && domain.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_')
        }))
    .then_some(domain)
}

// ---------- automatic configuration scripts ----------

/// One directive of a script's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Directive {
    Direct,
    /// A proxy, as `host[:port]`.
    Via(ProxyKind, String),
}

impl Directive {
    fn proxy_url(&self) -> Option<Url> {
        match self {
            Self::Direct => None,
            Self::Via(kind, address) => proxy_url(*kind, address),
        }
    }
}

/// What a configuration script says, read as text.
#[derive(Debug, PartialEq, Eq)]
pub enum ScriptAnswer {
    /// Every proxy the script can name is the same server.
    Single(Url),
    /// The script only ever asks for a direct connection.
    Direct,
    /// The script names several servers or assembles its answer in code.
    Unresolved,
}

/// Reads the proxies a script can name from its string literals. The script
/// is JavaScript and is not run; only an answer every literal agrees on is
/// taken, so a rule that cannot be evaluated here never turns into a guess.
pub fn resolve_script(text: &str) -> ScriptAnswer {
    let mut servers: Vec<Url> = Vec::new();
    let mut direct = false;
    for literal in string_literals(text) {
        let Some(list) = parse_directive_list(&literal) else {
            continue;
        };
        // A list is tried in order, so its first proxy is the one that
        // carries the request.
        match list
            .iter()
            .find(|directive| matches!(directive, Directive::Via(..)))
        {
            None => direct = true,
            Some(first) => {
                let Some(url) = first.proxy_url() else {
                    continue;
                };
                merge_server(&mut servers, url);
            }
        }
    }
    if let [single] = servers.as_slice() {
        return ScriptAnswer::Single(single.clone());
    }
    if servers.is_empty() && direct {
        return ScriptAnswer::Direct;
    }
    ScriptAnswer::Unresolved
}

/// Records `url` unless the same server is already recorded; when it is, the
/// plain HTTP spelling wins, since every proxy tool serves that.
fn merge_server(servers: &mut Vec<Url>, url: Url) {
    let position = servers.iter().position(|known| same_server(known, &url));
    match position {
        None => servers.push(url),
        Some(index) => {
            if url.scheme() == "http" && servers[index].scheme() != "http" {
                servers[index] = url;
            }
        }
    }
}

/// Whether two proxy URLs name the same server, whatever protocol they name.
fn same_server(first: &Url, second: &Url) -> bool {
    first.host_str() == second.host_str() && first.port() == second.port()
}

/// Parses one `PROXY host:port; SOCKS5 host:port; DIRECT` answer. `None` when
/// the literal is not such an answer, or names a directive this application
/// cannot honour — the list then cannot be taken as written.
pub fn parse_directive_list(literal: &str) -> Option<Vec<Directive>> {
    let mut directives = Vec::new();
    for entry in literal.split(';').map(str::trim) {
        if entry.is_empty() {
            continue;
        }
        let mut words = entry.splitn(2, char::is_whitespace);
        let name = words.next().unwrap_or_default().trim().to_ascii_uppercase();
        let argument = words.next().unwrap_or_default().trim();
        if argument.chars().any(char::is_whitespace) {
            return None;
        }
        let directive = match name.as_str() {
            "DIRECT" if argument.is_empty() => Directive::Direct,
            "PROXY" | "HTTP" if !argument.is_empty() => {
                Directive::Via(ProxyKind::Http, argument.to_owned())
            }
            "HTTPS" if !argument.is_empty() => {
                Directive::Via(ProxyKind::Https, argument.to_owned())
            }
            "SOCKS" | "SOCKS5" if !argument.is_empty() => {
                Directive::Via(ProxyKind::Socks5, argument.to_owned())
            }
            _ => return None,
        };
        directives.push(directive);
    }
    (!directives.is_empty()).then_some(directives)
}

/// The contents of every string literal in JavaScript source, with comments
/// skipped so an apostrophe in a comment cannot be mistaken for a quote.
fn string_literals(source: &str) -> Vec<String> {
    let mut literals = Vec::new();
    let mut buffer: Option<String> = None;
    let mut characters = source.chars().peekable();
    while let Some(character) = characters.next() {
        if let Some(text) = buffer.as_mut() {
            match character {
                '\\' => {
                    if let Some(escaped) = characters.next() {
                        text.push(escaped);
                    }
                }
                '"' | '\'' | '`' => literals.push(buffer.take().unwrap_or_default()),
                _ => text.push(character),
            }
            continue;
        }
        match character {
            '/' if characters.peek() == Some(&'/') => {
                for next in characters.by_ref() {
                    if next == '\n' {
                        break;
                    }
                }
            }
            '/' if characters.peek() == Some(&'*') => {
                characters.next();
                let mut previous = '\0';
                for next in characters.by_ref() {
                    if previous == '*' && next == '/' {
                        break;
                    }
                    previous = next;
                }
            }
            '"' | '\'' | '`' => buffer = Some(String::new()),
            _ => {}
        }
    }
    literals
}

// ---------- environment variables and Internet Settings ----------

/// The proxy the process environment names, with curl's rules: `ALL_PROXY`
/// covers both schemes unless a scheme-specific variable is set, `NO_PROXY`
/// lists what bypasses it, and an uppercase `HTTP_PROXY` is ignored under CGI,
/// where a client could inject it. `get` reads one variable.
pub fn resolve_environment(get: impl Fn(&str) -> Option<String>) -> Option<SystemProxy> {
    let all = first_variable(&get, &["ALL_PROXY", "all_proxy"]);
    let http_names: &[&str] = if get("REQUEST_METHOD").is_some() {
        &["http_proxy"]
    } else {
        &["HTTP_PROXY", "http_proxy"]
    };
    let for_http = first_variable(&get, http_names)
        .or_else(|| all.clone())
        .and_then(|value| parse_env_proxy(&value));
    let for_https = first_variable(&get, &["HTTPS_PROXY", "https_proxy"])
        .or(all)
        .and_then(|value| parse_env_proxy(&value));
    if for_http.is_none() && for_https.is_none() {
        return None;
    }
    let bypass =
        parse_no_proxy(&first_variable(&get, &["NO_PROXY", "no_proxy"]).unwrap_or_default());
    Some(SystemProxy::new(
        for_http,
        for_https,
        bypass,
        SystemProxySource::Environment,
    ))
}

/// The first of `names` that is set to something other than whitespace.
fn first_variable(get: impl Fn(&str) -> Option<String>, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        get(name)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// An environment value: a URL, or a bare `host[:port]`, which means HTTP.
fn parse_env_proxy(value: &str) -> Option<Url> {
    let url = if value.contains("://") {
        Url::parse(value).ok()?
    } else {
        Url::parse(&format!("http://{value}")).ok()?
    };
    url.host_str()?;
    matches!(url.scheme(), "http" | "https" | "socks5" | "socks5h").then_some(url)
}

/// The proxy settings Windows keeps for the current user, as the "Proxy"
/// page of its settings shows them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InternetSettings {
    /// The manual proxy is switched on.
    pub enabled: bool,
    /// `ProxyServer`.
    pub server: String,
    /// `ProxyOverride`.
    pub bypass: String,
    /// `AutoConfigURL`: the automatic configuration script.
    pub script: String,
}

/// What Internet Settings ask for.
#[derive(Debug, PartialEq, Eq)]
pub enum Configured {
    Manual(SystemProxy),
    /// Read the script at this URL.
    Script(String),
    Nothing,
}

/// Reads Internet Settings in Windows' own order: a script, when one is
/// named, decides before the manual proxy.
pub fn from_internet_settings(settings: &InternetSettings) -> Configured {
    let script = settings.script.trim();
    if !script.is_empty() {
        return Configured::Script(script.to_owned());
    }
    if settings.enabled {
        let assignment = parse_proxy_server(&settings.server);
        let for_http = assignment.http.or_else(|| assignment.socks.clone());
        let for_https = assignment.https.or(assignment.socks);
        if for_http.is_some() || for_https.is_some() {
            return Configured::Manual(SystemProxy::new(
                for_http,
                for_https,
                parse_proxy_override(&settings.bypass),
                SystemProxySource::Static,
            ));
        }
    }
    Configured::Nothing
}

/// Resolves the system proxy: the environment first, then Internet Settings,
/// reading a named script through `script`. Safe to call as often as the
/// settings may change — a recent script is reused.
pub async fn resolve_with(
    settings: Option<InternetSettings>,
    get: impl Fn(&str) -> Option<String>,
    script: &mut ScriptCache,
) -> Resolution {
    if let Some(proxy) = resolve_environment(get) {
        return in_use(proxy);
    }
    match settings.as_ref().map(from_internet_settings) {
        Some(Configured::Manual(proxy)) => in_use(proxy),
        Some(Configured::Script(url)) => {
            // A script that only asks for a direct connection is still an
            // answer worth naming; a script that cannot be used says why.
            let Some(text) = script.text(&url).await else {
                return Resolution {
                    proxy: None,
                    source: None,
                    note: Some(SystemProxyNote::ScriptUnreachable),
                };
            };
            match resolve_script(&text) {
                ScriptAnswer::Single(url) => in_use(SystemProxy::new(
                    Some(url.clone()),
                    Some(url),
                    BypassList::default(),
                    SystemProxySource::AutoConfig,
                )),
                ScriptAnswer::Direct => Resolution {
                    proxy: None,
                    source: Some(SystemProxySource::AutoConfig),
                    note: None,
                },
                ScriptAnswer::Unresolved => Resolution {
                    proxy: None,
                    source: None,
                    note: Some(SystemProxyNote::ScriptUnresolved),
                },
            }
        }
        Some(Configured::Nothing) | None => Resolution::default(),
    }
}

fn in_use(proxy: SystemProxy) -> Resolution {
    Resolution {
        proxy: Some(proxy),
        source: None,
        note: None,
    }
}

/// The configuration script last read, so a remote script is not downloaded
/// on every check.
#[derive(Debug, Default)]
pub struct ScriptCache {
    url: String,
    text: Option<String>,
    read_at: Option<Instant>,
}

impl ScriptCache {
    /// The script at `url`: a copy younger than [`SCRIPT_TTL`] when there is
    /// one, otherwise a fresh read. `None` when it cannot be read.
    pub async fn text(&mut self, url: &str) -> Option<String> {
        if self.url == url
            && let Some(text) = &self.text
            && self
                .read_at
                .is_some_and(|read_at| read_at.elapsed() < SCRIPT_TTL)
        {
            return Some(text.clone());
        }
        let text = read_script(url).await;
        url.clone_into(&mut self.url);
        self.text.clone_from(&text);
        self.read_at = Some(Instant::now());
        text
    }
}

async fn read_script(url: &str) -> Option<String> {
    let (scheme, _) = url.split_once("://")?;
    let bytes = if scheme.eq_ignore_ascii_case("file") {
        read_script_file(url)?
    } else if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") {
        download_script(url).await?
    } else {
        return None;
    };
    let text = String::from_utf8_lossy(&bytes);
    Some(text.trim_start_matches('\u{feff}').to_owned())
}

/// Fetches the script directly — it is what decides which proxy to use —
/// within a short time and size, without following redirects.
async fn download_script(url: &str) -> Option<Vec<u8>> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(SCRIPT_CONNECT_TIMEOUT)
        .timeout(SCRIPT_TIMEOUT)
        .build()
        .ok()?;
    let mut response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if bytes.len().saturating_add(chunk.len()) > MAX_SCRIPT_BYTES {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    Some(bytes)
}

/// A `file://` script, read within the same size bound.
fn read_script_file(url: &str) -> Option<Vec<u8>> {
    let path = url.get(7..)?;
    // `file:///C:/…` is a drive path with a leading slash; `file://host/…`
    // is a share and stays as it is.
    let path = match path.strip_prefix('/') {
        Some(drive) if drive.as_bytes().get(1) == Some(&b':') => drive,
        _ => path,
    };
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(u64::try_from(MAX_SCRIPT_BYTES + 1).unwrap_or(u64::MAX))
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= MAX_SCRIPT_BYTES).then_some(bytes)
}

/// The current user's Internet Settings.
#[cfg(windows)]
pub fn read_internet_settings() -> Option<InternetSettings> {
    let key = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
        .ok()?;
    Some(InternetSettings {
        enabled: key.get_u32("ProxyEnable").unwrap_or(0) == 1,
        server: key.get_string("ProxyServer").unwrap_or_default(),
        bypass: key.get_string("ProxyOverride").unwrap_or_default(),
        script: key.get_string("AutoConfigURL").unwrap_or_default(),
    })
}

/// Resolves the system proxy from this machine's real settings.
#[cfg(windows)]
pub async fn resolve(script: &mut ScriptCache) -> Resolution {
    resolve_with(
        read_internet_settings(),
        |name| std::env::var(name).ok(),
        script,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fixture URL; `None` when the fixture itself is mistyped.
    fn url(text: &str) -> Option<Url> {
        Url::parse(text).ok()
    }

    fn bypassed<'a>(list: &BypassList, hosts: &[&'a str]) -> Vec<&'a str> {
        hosts
            .iter()
            .copied()
            .filter(|host| list.matches(host))
            .collect()
    }

    #[test]
    fn a_proxy_server_names_one_proxy_or_one_per_protocol() {
        let plain = parse_proxy_server("127.0.0.1:7897");
        assert_eq!(plain.http, url("http://127.0.0.1:7897"));
        assert_eq!(plain.https, url("http://127.0.0.1:7897"));
        assert_eq!(plain.socks, None);

        let split =
            parse_proxy_server("http=10.0.0.1:8080; https=10.0.0.2:8443 ; socks=10.0.0.3:1080");
        assert_eq!(split.http, url("http://10.0.0.1:8080"));
        // `https=` names the proxy for https requests; it speaks HTTP itself.
        assert_eq!(split.https, url("http://10.0.0.2:8443"));
        assert_eq!(split.socks, url("socks5://10.0.0.3:1080"));

        let http_only = parse_proxy_server("http=10.0.0.1:8080");
        assert_eq!(http_only.http, url("http://10.0.0.1:8080"));
        assert_eq!(http_only.https, None, "an unnamed protocol goes direct");
        assert_eq!(http_only.socks, None);
    }

    #[test]
    fn a_proxy_server_without_a_port_defaults_to_eighty_and_ipv6_is_bracketed() {
        assert_eq!(
            parse_proxy_server("proxy.corp.example").https,
            url("http://proxy.corp.example:80")
        );
        assert_eq!(
            parse_proxy_server("[::1]:7897").http,
            url("http://[::1]:7897")
        );
        assert_eq!(
            parse_proxy_server("socks=[::1]").socks,
            url("socks5://[::1]:1080")
        );
        assert_eq!(
            parse_proxy_server("https= https://proxy.corp.example:8443 ").https,
            url("https://proxy.corp.example:8443")
        );
    }

    #[test]
    fn a_proxy_server_that_is_not_an_address_is_dropped_not_guessed() {
        assert_eq!(parse_proxy_server(""), ServerAssignment::default());
        assert_eq!(parse_proxy_server(" ; "), ServerAssignment::default());
        assert_eq!(
            parse_proxy_server("not a proxy:port"),
            ServerAssignment::default()
        );
        assert_eq!(parse_proxy_server("http://"), ServerAssignment::default());
        assert_eq!(parse_proxy_server("ftp=10.0.0.1:21").http, None);
        assert_eq!(parse_proxy_server("user:pass@10.0.0.1:8080").http, None);
        assert_eq!(parse_proxy_server("10.0.0.1:99999").http, None);
    }

    #[test]
    fn a_proxy_override_reads_like_windows_and_loopback_always_bypasses() {
        let list = parse_proxy_override(
            "<local>;localhost;127.*;10.*;172.16.*;192.168.*;*.corp.example;10.0.0.0/8",
        );
        assert_eq!(list.len(), 8);
        assert_eq!(
            bypassed(
                &list,
                &[
                    "intranet",
                    "localhost",
                    "127.0.0.1",
                    "10.1.2.3",
                    "172.16.0.5",
                    "192.168.1.1",
                    "a.b.corp.example",
                    "corp.example",
                    "10.9.9.9",
                    "8.8.8.8",
                    "172.32.0.1",
                    "notcorp.example",
                    "xcorp.example",
                    "192.168.1.1.example.org",
                ]
            ),
            [
                "intranet",
                "localhost",
                "127.0.0.1",
                "10.1.2.3",
                "172.16.0.5",
                "192.168.1.1",
                "a.b.corp.example",
                "corp.example",
                "10.9.9.9",
            ]
        );
        // `<local>` is about names without a dot, not about addresses.
        assert!(!list.matches("fe80::1"));

        let empty = BypassList::default();
        for host in [
            "localhost",
            "api.localhost",
            "127.0.0.1",
            "[::1]",
            "::1",
            "[::ffff:127.0.0.1]",
        ] {
            assert!(empty.matches(host), "{host} is this machine");
        }
        assert_eq!(
            bypassed(&empty, &["example.com", "10.0.0.1", "[::ffff:10.0.0.1]"]),
            Vec::<&str>::new()
        );
        assert!(parse_proxy_override("*").matches("example.com"));
        assert!(!parse_proxy_override("[").matches("["));
    }

    #[test]
    fn a_no_proxy_list_reads_like_curl() {
        let list = parse_no_proxy(
            "localhost, 127.0.0.1, .example.com ,192.168.0.0/16,10.0.0.1:8080,[2001:db8::1]:443,2001:db8::/32",
        );
        assert_eq!(list.len(), 7);
        assert_eq!(
            bypassed(
                &list,
                &[
                    "example.com",
                    "api.example.com",
                    "192.168.1.1",
                    "10.0.0.1",
                    "[2001:db8::1]",
                    "2001:db8::ffff",
                    "2001:db8:1::1",
                    "notexample.com",
                    "myexample.com",
                    "192.169.1.1",
                    "10.0.0.2",
                    "2001:db9::1",
                ]
            ),
            [
                "example.com",
                "api.example.com",
                "192.168.1.1",
                "10.0.0.1",
                "[2001:db8::1]",
                "2001:db8::ffff",
                "2001:db8:1::1",
            ]
        );
        assert!(parse_no_proxy("*").matches("example.com"));
    }

    #[test]
    fn a_single_answer_script_names_its_proxy() {
        let clash = r#"function FindProxyForURL(url, host) { return "PROXY 127.0.0.1:7897; SOCKS5 127.0.0.1:7897; DIRECT"; }"#;
        assert_eq!(
            resolve_script(clash),
            ScriptAnswer::Single(url("http://127.0.0.1:7897").expect("url"))
        );

        // A rule script repeats its one proxy through a variable; comments
        // and the string builder in the rules do not disturb the reading.
        let rules = r#"
// don't proxy what the rules send direct
var proxy = "PROXY 127.0.0.1:7897;SOCKS5 127.0.0.1:7897";
/* the list below is generated; it's long */
if (shExpMatch(url, "http*")) return proxy;
if (dnsDomainIs(host, "cn")) { return "DIRECT"; }
return "SOCKS5 127.0.0.1:7897";
"#;
        assert_eq!(
            resolve_script(rules),
            ScriptAnswer::Single(url("http://127.0.0.1:7897").expect("url"))
        );

        assert_eq!(
            resolve_script(r#"return "https proxy.secure.example:443";"#),
            ScriptAnswer::Single(url("https://proxy.secure.example:443").expect("url"))
        );
        assert_eq!(
            resolve_script(r#"return "SOCKS5 socks.example";"#),
            ScriptAnswer::Single(url("socks5://socks.example:1080").expect("url"))
        );
        assert_eq!(
            resolve_script(r#"if (a) return "DIRECT"; return "direct";"#),
            ScriptAnswer::Direct
        );
    }

    #[test]
    fn a_script_that_could_name_another_proxy_is_not_guessed_at() {
        assert_eq!(
            resolve_script(r#"if (a) return "PROXY 10.0.0.1:8080"; return "PROXY 10.0.0.2:8080";"#),
            ScriptAnswer::Unresolved
        );
        assert_eq!(
            resolve_script(r#"if (a) return "PROXY 10.0.0.1:8080"; return "PROXY 10.0.0.1:8081";"#),
            ScriptAnswer::Unresolved
        );
        assert_eq!(
            resolve_script(r#"return "PROXY " + host + ":8080";"#),
            ScriptAnswer::Unresolved
        );
        assert_eq!(
            resolve_script(r#"return "SOCKS4 socks.example:1080";"#),
            ScriptAnswer::Unresolved
        );
        assert_eq!(resolve_script(""), ScriptAnswer::Unresolved);
    }

    #[test]
    fn string_literals_skip_comments_and_unescape() {
        assert_eq!(
            string_literals(
                r#"// it's commented out: "PROXY old:1"
/* "PROXY older:2" */ var a = 'PROXY new:3'; var b = "a \"PROXY x:1\" b";"#
            ),
            ["PROXY new:3", "a \"PROXY x:1\" b"]
        );
    }

    #[test]
    fn environment_variables_win_and_follow_curls_rules() {
        let values = |name: &str| match name {
            "HTTP_PROXY" => Some("10.0.0.2:3128".to_owned()),
            "HTTPS_PROXY" => Some("http://user:secret@10.0.0.1:8080".to_owned()),
            "NO_PROXY" => Some("example.com".to_owned()),
            _ => None,
        };
        let resolved = resolve_environment(values).expect("environment names a proxy");
        assert_eq!(resolved.source, SystemProxySource::Environment);
        assert_eq!(
            resolved.view(),
            SystemProxyView {
                resolved: false,
                active: true,
                source: Some(SystemProxySource::Environment),
                http_endpoint: Some("http://10.0.0.2:3128".to_owned()),
                https_endpoint: Some("http://10.0.0.1:8080".to_owned()),
                bypass_rules: 1,
                note: None,
            },
            "the view never shows userinfo"
        );
        assert_eq!(
            endpoint(resolved.https.as_ref().expect("https")),
            "http://10.0.0.1:8080"
        );
        let rendered = format!("{resolved:?}");
        assert!(rendered.contains("10.0.0.1:8080"), "{rendered}");
        assert!(
            !rendered.contains("user:"),
            "Debug never shows userinfo: {rendered}"
        );

        let all = resolve_environment(|name| {
            (name == "all_proxy").then(|| "socks5://127.0.0.1:1080".to_owned())
        })
        .expect("all_proxy covers both schemes");
        assert_eq!(all.http, url("socks5://127.0.0.1:1080"));
        assert_eq!(all.https, url("socks5://127.0.0.1:1080"));

        // Under CGI an injected uppercase variable is ignored.
        let cgi = resolve_environment(|name| match name {
            "REQUEST_METHOD" => Some("GET".to_owned()),
            "HTTP_PROXY" => Some("10.0.0.9:9".to_owned()),
            "http_proxy" => Some("10.0.0.2:3128".to_owned()),
            _ => None,
        })
        .expect("the lowercase variable is honoured");
        assert_eq!(cgi.http, url("http://10.0.0.2:3128"));

        assert_eq!(resolve_environment(|_: &str| None::<String>), None);
        assert_eq!(
            resolve_environment(|name| (name == "HTTP_PROXY").then(|| "  ".to_owned())),
            None
        );
        assert_eq!(
            resolve_environment(|name| (name == "HTTP_PROXY").then(|| "ftp://x".to_owned())),
            None
        );
    }

    #[test]
    fn internet_settings_prefer_the_script_then_the_manual_proxy() {
        let manual = from_internet_settings(&InternetSettings {
            enabled: true,
            server: "127.0.0.1:7897".to_owned(),
            bypass: "<local>;localhost;127.*".to_owned(),
            script: String::new(),
        });
        assert_eq!(
            manual,
            Configured::Manual(SystemProxy::new(
                url("http://127.0.0.1:7897"),
                url("http://127.0.0.1:7897"),
                parse_proxy_override("<local>;localhost;127.*"),
                SystemProxySource::Static,
            ))
        );
        assert_eq!(
            from_internet_settings(&InternetSettings {
                enabled: true,
                server: "127.0.0.1:7897".to_owned(),
                bypass: String::new(),
                script: "http://127.0.0.1:14711/commands/pac".to_owned(),
            }),
            Configured::Script("http://127.0.0.1:14711/commands/pac".to_owned()),
            "a script decides before the manual proxy"
        );
        assert_eq!(
            from_internet_settings(&InternetSettings {
                enabled: true,
                server: "not a proxy".to_owned(),
                bypass: String::new(),
                script: String::new(),
            }),
            Configured::Nothing,
            "a manual proxy that is not an address is not used"
        );
        assert_eq!(
            from_internet_settings(&InternetSettings::default()),
            Configured::Nothing
        );
    }

    #[test]
    fn the_resolved_proxy_routes_by_scheme_and_honours_its_bypass_list() {
        let resolved = SystemProxy::new(
            url("http://127.0.0.1:7897"),
            url("http://127.0.0.1:7897"),
            parse_proxy_override("<local>;*.corp.example"),
            SystemProxySource::Static,
        );
        assert_eq!(resolved.view().bypass_rules, 2);
        for (text, expected) in [
            ("https://api.example.com/v1", Some("http://127.0.0.1:7897")),
            ("http://api.example.com/v1", Some("http://127.0.0.1:7897")),
            ("https://intranet/", None),
            ("https://a.corp.example/", None),
            ("https://127.0.0.1:4000/v1", None),
            ("ftp://api.example.com/", None),
        ] {
            assert_eq!(
                resolved.intercept(&Url::parse(text).expect("url")),
                expected.map(|value| Url::parse(value).expect("proxy url")),
                "{text}"
            );
        }

        let split = SystemProxy::new(
            None,
            url("http://127.0.0.1:7897"),
            BypassList::default(),
            SystemProxySource::Static,
        );
        assert_eq!(
            split.intercept(&Url::parse("http://a.example/").expect("url")),
            None,
            "a scheme without a proxy goes direct"
        );
        assert!(
            split
                .intercept(&Url::parse("https://a.example/").expect("url"))
                .is_some()
        );
    }

    #[test]
    fn wildcard_patterns_match_like_windows() {
        for (pattern, text, expected) in [
            ("*.example.com", "a.example.com", true),
            ("*.example.com", "example.com", false),
            ("*.example.com", "a.example.org", false),
            ("127.*", "127.0.0.1", true),
            ("127.*", "1270.0.0.1", false),
            ("192.168.*", "192.168.0.5", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("*.*", "a.b", true),
            ("*.*", "ab", false),
            ("", "", true),
            ("abc", "ab", false),
            ("a*b*c", "aXbYc", true),
            ("a*b*c", "aXcYb", false),
            ("*abc", "xxabc", true),
        ] {
            assert_eq!(
                wildcard_match(pattern, text),
                expected,
                "{pattern} vs {text}"
            );
        }
    }

    #[test]
    fn networks_match_within_their_prefix() {
        let net = IpNetwork::parse("192.168.0.0/16").expect("network");
        assert!(net.contains("192.168.1.1".parse().expect("ip")));
        assert!(!net.contains("192.169.1.1".parse().expect("ip")));
        assert!(!net.contains("::1".parse().expect("ip")));
        assert_eq!(IpNetwork::parse("10.0.0.1/33"), None);
        assert_eq!(IpNetwork::parse("::1/129"), None);
        assert_eq!(IpNetwork::parse("example.com/8"), None);
        assert!(
            IpNetwork::parse("::/0")
                .expect("network")
                .contains("2001:db8::1".parse().expect("ip"))
        );
    }
}
