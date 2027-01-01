//! The explicit proxy setting must route provider traffic, not merely persist
//! a string. A loopback "proxy" records the absolute request URI; the origin
//! server must never see the request. The system route is held to the same
//! standard: a proxy the system resolves must carry the request, loopback
//! must stay off it, and a changed system proxy must apply at once.

mod common;

use common::{RecordingServer, json_response, spawn_router};
use tokenowl_lib::networking::{HttpClient, HttpClientConfig};

#[test]
fn an_explicit_proxy_receives_the_absolute_request_uri() {
    let proxy = spawn_router(|path| (json_response("200 OK", r#"{"ok":true}"#), path.to_owned()));
    let origin = spawn_router(|_| (json_response("200 OK", r#"{"origin":true}"#), String::new()));
    let target = format!("{}/v1/quota", origin.base_url);

    let client = HttpClient::new(HttpClientConfig {
        proxy: Some(proxy.base_url.clone()),
        ..HttpClientConfig::default()
    })
    .expect("proxy client builds");
    let response = tauri::async_runtime::block_on(async {
        // A single configured proxy URL keeps the historical meaning: every
        // route resolves to it, so an international request uses it.
        let http = client.route(&tokenowl_lib::domain::provider::ProviderRegion::Global);
        let request = http.get(&target);
        http.send_capped(request)
            .await
            .expect("proxied request succeeds")
    });

    assert_eq!(response.status, 200);
    assert_eq!(response.body, r#"{"ok":true}"#);
    let seen = proxy.requested_paths();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0], target,
        "an HTTP proxy receives the absolute target URI"
    );
    assert!(
        origin.requested_paths().is_empty(),
        "the origin must not be contacted directly when a proxy is configured"
    );
}

/// The routing policy is the real feature: a domestic provider must reach
/// the origin directly while an international one leaves through the proxy,
/// and neither request may take the other's path.
#[test]
fn region_routing_keeps_domestic_direct_and_international_proxied() {
    use std::sync::Arc;
    use tokenowl_lib::domain::provider::ProviderRegion;
    use tokenowl_lib::networking::{ProxyRoute, ProxyRouting, ProxyState};

    let proxy = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"proxy"}"#),
            path.to_owned(),
        )
    });
    let origin = spawn_router(|_| {
        (
            json_response("200 OK", r#"{"via":"origin"}"#),
            String::new(),
        )
    });
    let target = format!("{}/v1/quota", origin.base_url);

    let state = Arc::new(ProxyState::new(
        ProxyRouting {
            domestic: ProxyRoute::Direct,
            international: ProxyRoute::Custom,
        },
        Some(proxy.base_url.clone()),
    ));
    let client = HttpClient::with_state(HttpClientConfig::default(), Some(Arc::clone(&state)))
        .expect("routed client builds");

    let domestic = tauri::async_runtime::block_on(async {
        let http = client.route(&ProviderRegion::China);
        let request = http.get(&target);
        http.send_capped(request)
            .await
            .expect("direct request succeeds")
    });
    assert_eq!(domestic.body, r#"{"via":"origin"}"#);
    assert_eq!(origin.requested_paths().len(), 1);
    assert!(
        proxy.requested_paths().is_empty(),
        "domestic traffic must not touch the proxy"
    );

    let international = tauri::async_runtime::block_on(async {
        let http = client.route(&ProviderRegion::Global);
        let request = http.get(&target);
        http.send_capped(request)
            .await
            .expect("proxied request succeeds")
    });
    assert_eq!(international.body, r#"{"via":"proxy"}"#);
    assert_eq!(proxy.requested_paths().len(), 1);
    assert_eq!(
        proxy.requested_paths()[0],
        target,
        "the proxy receives the absolute target URI"
    );
    assert_eq!(
        origin.requested_paths().len(),
        1,
        "the international request never reached the origin directly"
    );
}

/// Changing the policy mid-session applies to the very next request: the
/// adapters share one live state and never need a restart.
#[test]
fn a_routing_change_applies_to_the_next_request() {
    use std::sync::Arc;
    use tokenowl_lib::domain::provider::ProviderRegion;
    use tokenowl_lib::networking::{ProxyRoute, ProxyRouting, ProxyState};

    let proxy = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"proxy"}"#),
            path.to_owned(),
        )
    });
    let origin = spawn_router(|_| {
        (
            json_response("200 OK", r#"{"via":"origin"}"#),
            String::new(),
        )
    });
    let target = format!("{}/v1/quota", origin.base_url);

    let state = Arc::new(ProxyState::new(
        ProxyRouting {
            domestic: ProxyRoute::Direct,
            international: ProxyRoute::Direct,
        },
        Some(proxy.base_url.clone()),
    ));
    let client = HttpClient::with_state(HttpClientConfig::default(), Some(Arc::clone(&state)))
        .expect("routed client builds");

    let first = tauri::async_runtime::block_on(async {
        let http = client.route(&ProviderRegion::Global);
        http.send_capped(http.get(&target))
            .await
            .expect("first request")
    });
    assert_eq!(first.body, r#"{"via":"origin"}"#);

    state.set_routing(ProxyRouting {
        domestic: ProxyRoute::Direct,
        international: ProxyRoute::Custom,
    });

    let second = tauri::async_runtime::block_on(async {
        let http = client.route(&ProviderRegion::Global);
        http.send_capped(http.get(&target))
            .await
            .expect("second request")
    });
    assert_eq!(second.body, r#"{"via":"proxy"}"#);
    assert_eq!(proxy.requested_paths().len(), 1);
}

/// The adapter must resolve the route from the account's own region: the
/// classification is what makes "domestic direct, international proxied"
/// true for real refreshes, not just for transport-level calls.
#[test]
fn the_adapter_uses_the_route_for_the_accounts_region() {
    use std::sync::Arc;
    use tokenowl_lib::credentials::CredentialStore;
    use tokenowl_lib::domain::provider::{AuthMethod, OpenAiCompatibleConfig, ProviderRegion};
    use tokenowl_lib::networking::{ProxyRoute, ProxyRouting, ProxyState};
    use tokenowl_lib::providers::builtin::openai::OpenAiCompatibleAdapter;

    let proxy = spawn_router(|path| (json_response("200 OK", r#"{"used":1}"#), path.to_owned()));
    let origin = spawn_router(|path| (json_response("200 OK", r#"{"used":2}"#), path.to_owned()));

    let state = Arc::new(ProxyState::new(
        ProxyRouting {
            domestic: ProxyRoute::Direct,
            international: ProxyRoute::Custom,
        },
        Some(proxy.base_url.clone()),
    ));

    let mut config =
        OpenAiCompatibleConfig::new("fixture-region", "Fixture", origin.base_url.clone());
    config.auth_method = AuthMethod::None;
    config.region = ProviderRegion::China;
    config.quota_endpoint = Some("/quota".to_owned());
    let adapter = OpenAiCompatibleAdapter::with_shared_proxy(config.clone(), Arc::clone(&state))
        .expect("adapter");

    let store = CredentialStore::default();
    let domestic = tauri::async_runtime::block_on(adapter.fetch(&config, "account-1", &store))
        .expect("domestic fetch");
    assert_eq!(domestic.snapshots.len(), 1);
    assert_eq!(origin.requested_paths().len(), 1);
    assert!(proxy.requested_paths().is_empty(), "China must stay direct");

    // The same adapter, same client, same config except the region: the
    // international account leaves through the proxy.
    let mut overseas = config.clone();
    overseas.region = ProviderRegion::Global;
    tauri::async_runtime::block_on(adapter.fetch(&overseas, "account-1", &store))
        .expect("international fetch");
    assert_eq!(proxy.requested_paths().len(), 1);
    assert_eq!(
        origin.requested_paths().len(),
        1,
        "the proxied request did not reach the origin directly"
    );
}

// ---------- the system route ----------

use std::sync::Arc;
use tokenowl_lib::domain::provider::ProviderRegion;
use tokenowl_lib::networking::system_proxy::{
    self, BypassList, InternetSettings, ScriptCache, SystemProxyNote, SystemProxySource,
};
use tokenowl_lib::networking::{
    ProxyRouting, ProxyState, Resolution, SystemProxy, SystemProxyView,
};
use url::Url;

/// A name that does not resolve: a client that goes direct fails, while a
/// client that uses a proxy never resolves it — the proxy receives the name.
const UNRESOLVABLE: &str = "http://api.example.test/v1/quota";

fn resolved(proxy: Option<SystemProxy>) -> Resolution {
    Resolution {
        proxy,
        source: None,
        note: None,
    }
}

fn proxy_at(server: &RecordingServer, source: SystemProxySource) -> SystemProxy {
    let url = Url::parse(&server.base_url).expect("fixture proxy URL");
    SystemProxy::new(Some(url.clone()), Some(url), BypassList::default(), source)
}

fn state_with(proxy: Option<SystemProxy>) -> Arc<ProxyState> {
    let state = Arc::new(ProxyState::new(ProxyRouting::default(), None));
    assert!(
        state.set_system(resolved(proxy)),
        "the first resolution differs from the empty start"
    );
    state
}

fn routed(state: &Arc<ProxyState>, region: ProviderRegion, url: &str) -> Result<String, String> {
    let client = HttpClient::with_state(HttpClientConfig::default(), Some(Arc::clone(state)))
        .expect("client");
    tauri::async_runtime::block_on(async {
        let http = client.route(&region);
        let request = http.get(url);
        http.send_capped(request)
            .await
            .map(|response| response.body)
            .map_err(|error| format!("{:?}", error.code))
    })
}

#[test]
fn a_resolved_system_proxy_carries_the_system_route() {
    let proxy = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"system proxy"}"#),
            path.to_owned(),
        )
    });
    let state = state_with(Some(proxy_at(&proxy, SystemProxySource::Static)));

    assert_eq!(
        routed(&state, ProviderRegion::Global, UNRESOLVABLE).expect("through the proxy"),
        r#"{"via":"system proxy"}"#
    );
    assert_eq!(
        proxy.requested_paths(),
        [UNRESOLVABLE],
        "the proxy receives the absolute request URI"
    );
    assert_eq!(
        state.system_view(),
        SystemProxyView {
            resolved: true,
            active: true,
            source: Some(SystemProxySource::Static),
            http_endpoint: Some(proxy.base_url.clone()),
            https_endpoint: Some(proxy.base_url.clone()),
            bypass_rules: 0,
            note: None,
        }
    );
}

#[test]
fn a_loopback_target_never_takes_the_system_proxy() {
    let proxy = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"proxy"}"#),
            path.to_owned(),
        )
    });
    let origin = spawn_router(|_| {
        (
            json_response("200 OK", r#"{"via":"origin"}"#),
            String::new(),
        )
    });
    let state = state_with(Some(proxy_at(&proxy, SystemProxySource::Static)));
    let local = format!("{}/v1/quota", origin.base_url);

    // The system route is chosen for an international provider, and this
    // machine's own service still answers directly.
    assert_eq!(
        routed(&state, ProviderRegion::Global, &local).expect("loopback"),
        r#"{"via":"origin"}"#
    );
    assert_eq!(origin.requested_paths().len(), 1);
    assert!(
        proxy.requested_paths().is_empty(),
        "a machine's own services are never sent through a proxy"
    );
}

#[test]
fn a_changed_system_proxy_is_used_by_the_very_next_request() {
    let first = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"first"}"#),
            path.to_owned(),
        )
    });
    let second = spawn_router(|path| {
        (
            json_response("200 OK", r#"{"via":"second"}"#),
            path.to_owned(),
        )
    });
    let state = Arc::new(ProxyState::new(ProxyRouting::default(), None));
    assert!(state.set_system(resolved(Some(proxy_at(
        &first,
        SystemProxySource::AutoConfig
    )))));
    assert_eq!(
        routed(&state, ProviderRegion::Global, UNRESOLVABLE).expect("first"),
        r#"{"via":"first"}"#
    );

    // Switching the proxy tool's port, or the system proxy itself: the next
    // request must leave through the new one, not through a connection that
    // was pooled for the previous one.
    assert!(state.set_system(resolved(Some(proxy_at(
        &second,
        SystemProxySource::AutoConfig
    )))));
    assert_eq!(
        routed(&state, ProviderRegion::Global, UNRESOLVABLE).expect("second"),
        r#"{"via":"second"}"#
    );
    assert_eq!(
        first.requested_paths().len(),
        1,
        "no pooled connection is reused"
    );
    assert_eq!(second.requested_paths().len(), 1);

    // The system proxy switched off: the route goes direct, which for a name
    // that does not resolve fails — and touches neither proxy.
    assert!(state.set_system(resolved(None)));
    assert!(
        routed(&state, ProviderRegion::Global, UNRESOLVABLE).is_err(),
        "with no system proxy the name is resolved locally and fails"
    );
    assert_eq!(first.requested_paths().len(), 1);
    assert_eq!(second.requested_paths().len(), 1);
    assert_eq!(
        state.system_view(),
        SystemProxyView {
            resolved: true,
            ..SystemProxyView::inactive(None, None)
        },
        "a recorded resolution describes the system route even when it is direct"
    );
    assert!(
        !state.set_system(resolved(None)),
        "the same resolution is not a change"
    );
}

#[test]
fn a_setup_script_is_downloaded_once_and_its_single_proxy_used() {
    let script = r#"function FindProxyForURL(url, host) { return "PROXY 10.9.8.7:7897; DIRECT"; }"#;
    let server = spawn_router(move |path| (json_response("200 OK", script), path.to_owned()));
    let settings = InternetSettings {
        // The script decides before the manual proxy, as in Windows.
        enabled: true,
        server: "10.0.0.1:1".to_owned(),
        bypass: String::new(),
        script: format!("{}/commands/pac", server.base_url),
    };
    let expected = SystemProxyView {
        resolved: false,
        active: true,
        source: Some(SystemProxySource::AutoConfig),
        http_endpoint: Some("http://10.9.8.7:7897".to_owned()),
        https_endpoint: Some("http://10.9.8.7:7897".to_owned()),
        bypass_rules: 0,
        note: None,
    };

    let mut cache = ScriptCache::default();
    let no_environment = |_: &str| None::<String>;
    let first = tauri::async_runtime::block_on(system_proxy::resolve_with(
        Some(settings.clone()),
        no_environment,
        &mut cache,
    ));
    assert_eq!(first.view(), expected);
    let again = tauri::async_runtime::block_on(system_proxy::resolve_with(
        Some(settings),
        no_environment,
        &mut cache,
    ));
    assert_eq!(again, first);
    assert_eq!(
        server.requested_paths(),
        ["/commands/pac"],
        "a recent script is reused rather than downloaded again"
    );

    // Environment variables come first, as they do for every command-line
    // tool on the machine.
    let from_environment = tauri::async_runtime::block_on(system_proxy::resolve_with(
        Some(InternetSettings {
            script: "http://127.0.0.1:1/pac".to_owned(),
            ..InternetSettings::default()
        }),
        |name| (name == "HTTPS_PROXY").then(|| "10.0.0.2:3128".to_owned()),
        &mut ScriptCache::default(),
    ));
    assert_eq!(
        from_environment.view().source,
        Some(SystemProxySource::Environment)
    );
    assert_eq!(
        from_environment.view().https_endpoint,
        Some("http://10.0.0.2:3128".to_owned())
    );

    // A script naming two servers is reported, never guessed at.
    let torn = spawn_router(|path| {
        (
            json_response(
                "200 OK",
                r#"if (a) return "PROXY 10.0.0.1:8080"; return "PROXY 10.0.0.2:8080";"#,
            ),
            path.to_owned(),
        )
    });
    let unresolved = tauri::async_runtime::block_on(system_proxy::resolve_with(
        Some(InternetSettings {
            script: format!("{}/pac", torn.base_url),
            ..InternetSettings::default()
        }),
        no_environment,
        &mut ScriptCache::default(),
    ));
    assert_eq!(
        unresolved.view(),
        SystemProxyView::inactive(None, Some(SystemProxyNote::ScriptUnresolved))
    );

    // A port nothing listens on: the route stays direct and says why.
    let listener = std::net::TcpListener::bind("127.0.0.1:1").or_else(|_| {
        drop(std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port"));
        std::net::TcpListener::bind("127.0.0.1:1")
    });
    drop(listener);
    let unreachable = tauri::async_runtime::block_on(system_proxy::resolve_with(
        Some(InternetSettings {
            script: "http://127.0.0.1:1/pac".to_owned(),
            ..InternetSettings::default()
        }),
        no_environment,
        &mut ScriptCache::default(),
    ));
    assert_eq!(
        unreachable.view(),
        SystemProxyView::inactive(None, Some(SystemProxyNote::ScriptUnreachable))
    );
}

/// Connections this process holds to `remote` (`host:port`), read from the
/// operating system's own table: evidence that does not depend on what the
/// proxy does with a request once it has it.
#[cfg(windows)]
fn connections_to(remote: &str) -> usize {
    let output = std::process::Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .output()
        .expect("netstat runs");
    let pid = std::process::id().to_string();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            fields.len() >= 5
                && fields[0] == "TCP"
                && fields[2] == remote
                && fields[3] == "ESTABLISHED"
                && fields[4] == pid
        })
        .count()
}

/// Descriptions of the proxy tunnels that are up. A proxy tool's tunnel
/// captures "direct" traffic too, which is why exits alone cannot tell the
/// two routes apart on such a machine.
#[cfg(windows)]
fn tunnel_adapters() -> Vec<String> {
    let output = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-NetAdapter | Where-Object Status -eq 'Up' | Where-Object { $_.InterfaceDescription -cmatch 'Meta Tunnel|Wintun|TAP-|TUN' } | Select-Object -ExpandProperty InterfaceDescription) -join ';'",
        ])
        .output()
        .expect("powershell runs");
    String::from_utf8_lossy(&output.stdout)
        .split(';')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The real thing, on a machine whose system proxy is a real one. The proxy
/// is resolved from the actual settings, an international endpoint is asked
/// for through the system route, and the operating system's connection table
/// is checked for this process's connection to the proxy. Whether the two
/// routes exit differently is reported too, but only as a yes or a no: no
/// address is ever printed, and with a tunnel adapter up the answer is "no"
/// even though the system route went through the proxy.
#[cfg(windows)]
#[test]
#[ignore = "reads this machine's proxy settings and contacts the network; run explicitly"]
fn the_real_system_proxy_is_reached_and_really_proxies() {
    let mut cache = ScriptCache::default();
    let resolution = tauri::async_runtime::block_on(system_proxy::resolve(&mut cache));
    let view = resolution.view();
    println!("system proxy: {view:?}");
    assert!(
        view.active,
        "this machine's system proxy must resolve to a proxy"
    );

    let endpoint = view.https_endpoint.clone().expect("an https endpoint");
    let address = endpoint
        .split_once("://")
        .map_or(endpoint.as_str(), |(_, rest)| rest);

    let state = state_with(resolution.proxy);
    let client = HttpClient::with_state(HttpClientConfig::default(), Some(state)).expect("client");
    let trace = "https://www.cloudflare.com/cdn-cgi/trace";
    let exit = |body: &str| {
        body.lines()
            .find_map(|line| line.strip_prefix("ip="))
            .map(str::to_owned)
    };
    let baseline = connections_to(address);

    // Direct first: whatever it does, it never adds a connection to the proxy.
    let direct = tauri::async_runtime::block_on(async {
        let http = client.direct();
        let request = http.get(trace);
        http.send_capped(request).await
    });
    let direct_exit = direct
        .as_ref()
        .ok()
        .and_then(|response| exit(&response.body));
    assert_eq!(
        connections_to(address),
        baseline,
        "the direct route never connects to the proxy"
    );

    // The system route: an international endpoint answers, and this process
    // holds a connection to the proxy that was not there before.
    let started = std::time::Instant::now();
    let via_system = tauri::async_runtime::block_on(async {
        let http = client.route(&ProviderRegion::Global);
        let request = http.get(trace);
        http.send_capped(request).await
    })
    .expect("the system route reaches an international endpoint");
    let elapsed = started.elapsed();
    assert_eq!(via_system.status, 200);
    let mut held = connections_to(address);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while held <= baseline && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
        held = connections_to(address);
    }
    assert!(
        held > baseline,
        "the system route leaves through the proxy port"
    );
    let proxied_exit = exit(&via_system.body);

    println!(
        "system route: 200 in {elapsed:?}; {} connection(s) to the proxy",
        held - baseline
    );
    println!(
        "direct route: {}",
        if direct.is_ok() { "200" } else { "failed" }
    );
    println!(
        "exits differ: {}",
        direct_exit
            .as_ref()
            .zip(proxied_exit.as_ref())
            .is_some_and(|(direct, proxied)| direct != proxied)
    );
    println!(
        "tunnel adapter up (it captures direct traffic as well): {:?}",
        tunnel_adapters()
    );
}
