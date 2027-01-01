use std::time::Duration;

pub struct CommunityInstance {
    pub url: String,
    pub label: String,
}

const FALLBACK_INSTANCES: &[(&str, &str)] = &[
    ("https://yopad.eu", "yopad.eu"),
    ("https://pad.disroot.org", "pad.disroot.org"),
    ("https://etherpad.wikimedia.org", "etherpad.wikimedia.org"),
    ("https://pad.riseup.net", "pad.riseup.net"),
];

pub async fn fetch_or_fallback() -> Vec<CommunityInstance> {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(3))
        .build()
    {
        Ok(c) => c,
        Err(_) => return fallback(),
    };
    let resp = match client
        .get("https://scanner.etherpad.org/instances.json")
        .send()
        .await
    {
        Ok(r) => r,
        Err(_) => return fallback(),
    };
    let body: serde_json::Value = match resp.json().await {
        Ok(b) => b,
        Err(_) => return fallback(),
    };
    let out = parse_instances(&body);
    if out.is_empty() { fallback() } else { out }
}

/// The usable entries of the scanner's `instances.json`: `https://` URLs
/// with a host and nothing after it, normalised to `https://host[:port]`.
/// Names lose control chars, since they are printed to the terminal.
pub fn parse_instances(body: &serde_json::Value) -> Vec<CommunityInstance> {
    let Some(arr) = body.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(url) = item["url"].as_str().and_then(clean_instance_url) else {
            continue;
        };
        let label = item["name"]
            .as_str()
            .map(crate::tui::sanitize::for_message)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| url.clone());
        out.push(CommunityInstance { url, label });
    }
    out
}

fn clean_instance_url(raw: &str) -> Option<String> {
    let u = url::Url::parse(raw).ok()?;
    if u.scheme() != "https"
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || !matches!(u.path(), "" | "/")
    {
        return None;
    }
    let host = u.host_str()?;
    Some(match u.port() {
        Some(p) => format!("https://{host}:{p}"),
        None => format!("https://{host}"),
    })
}

fn fallback() -> Vec<CommunityInstance> {
    FALLBACK_INSTANCES
        .iter()
        .map(|(url, label)| CommunityInstance {
            url: (*url).into(),
            label: (*label).into(),
        })
        .collect()
}
