//! `k8s.prometheusDiscover`, `k8s.prometheusQuery` and
//! `k8s.prometheusQueryRange` — reading a metrics backend the cluster already
//! runs, without installing anything.
//!
//! ## Why this exists
//!
//! [`crate::topology`] can say what a workload was BUILT to talk to, from its
//! configuration. It cannot say what actually happened: no request rate, no
//! error rate, no latency. Those live in a time series, and the only ones a
//! cluster is likely to already have are a Prometheus and whatever is feeding
//! it — Istio's `istio_requests_total`, Linkerd's `response_total`, Cilium
//! Hubble's flows, or an application's own RED metrics. One query path reaches
//! all of them, which is why this is a general capability and not a topology
//! detail: the Control Room's tiles need exactly the same thing.
//!
//! Nothing here installs a mesh or an agent. If the cluster has no Prometheus,
//! discovery returns nothing and every caller carries on without observed data.
//!
//! ## Reached through the API server, not a port-forward
//!
//! A Prometheus Service is a ClusterIP: srelens cannot dial it from the
//! machine. The obvious answer is a port-forward, and it is the wrong one — it
//! is a long-lived tunnel, a local port to allocate and free, and a lifetime to
//! manage for what should be one request.
//!
//! The API server already proxies to Services:
//!
//! ```text
//! /api/v1/namespaces/<ns>/services/<name>:<port>/proxy/api/v1/query?query=...
//! ```
//!
//! That runs over the connection and the credentials srelens already has, so it
//! works wherever `kubectl` works — including through a bastion, an OIDC login
//! or an exec plugin — and needs no new permission beyond `services/proxy`.
//! Nothing is left running afterwards.
//!
//! ## Discovery is deliberately suspicious
//!
//! Half the Services with `prometheus` in the name do not serve the query API:
//! `prometheus-operator` is a controller, `prometheus-node-exporter` and
//! `prometheus-kube-state-metrics` are exporters that are scraped BY
//! Prometheus, `alertmanager` and `pushgateway` are neither. Querying one of
//! those returns a 404 that looks like an outage rather than a mistake, so the
//! exclusions are as much of this module as the matches.

use std::collections::BTreeMap;
use std::sync::Arc;

use http::Request;
use k8s_openapi::api::core::v1::Service;
use kube::api::ListParams;
use kube::Api;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use srelens_capability::{Annotations, Capability, CapabilityError};

use crate::client_cache::ClientCache;
use crate::collections::{check_name, NameRule};
use crate::connect::request_timeout;

/// What is answering, when it can be told apart.
///
/// Only ever a hint for the caller's choice of query — every one of these
/// serves the Prometheus query API, which is the whole reason one path reaches
/// them all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum Flavour {
    Prometheus,
    Thanos,
    Mimir,
    VictoriaMetrics,
}

/// Where a query API is, in exactly the shape that addresses one.
///
/// The field is `service` and not `name` deliberately: a candidate IS a
/// [`crate::topology::PrometheusSource`] plus a flavour, so whatever discovery
/// returns can be handed straight to a query.
///
/// It was `name` once. The screen passed a candidate through unchanged and
/// every graph came back `invalid input: missing field "service"` — a mismatch
/// the compiler could not see across the IPC boundary, and which the screen's
/// own test could not either, because the fixture was written from the same
/// wrong assumption as the code. Making the two shapes compose is what stops
/// that, rather than a mapping step someone has to remember.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct PrometheusCandidate {
    pub namespace: String,
    pub service: String,
    pub port: i32,
    pub flavour: Flavour,
}

/// Service names that contain a match word but do not serve the query API.
///
/// Every one of these is a real thing found beside a Prometheus: two exporters
/// it scrapes, the controller that deploys it, and two parts of the alerting
/// path. Pointing a query at any of them fails in a way that reads like the
/// cluster is broken rather than like the wrong address.
const NOT_A_QUERY_API: &[&str] = &[
    "operator",
    "node-exporter",
    "kube-state-metrics",
    "alertmanager",
    "pushgateway",
    "adapter",
    "config-reloader",
    "blackbox",
    "snmp",
];

/// Ports a query API is served on, best first.
const QUERY_PORTS: &[i32] = &[9090, 10902, 8481, 8428, 9009];

fn flavour_of(name: &str) -> Option<Flavour> {
    if name.contains("thanos") {
        // Only the query layer answers PromQL; a sidecar, compactor or store
        // gateway does not.
        return name.contains("query").then_some(Flavour::Thanos);
    }
    if name.contains("victoria") || name.starts_with("vmselect") || name.starts_with("vmsingle") {
        return Some(Flavour::VictoriaMetrics);
    }
    if name.contains("mimir") {
        return name.contains("query").then_some(Flavour::Mimir);
    }
    name.contains("prometheus").then_some(Flavour::Prometheus)
}

/// The port to ask on: a named one first, since a chart that renames its port
/// is likelier to have moved it than to have kept 9090.
fn query_port(service: &Service) -> Option<i32> {
    let ports = service.spec.as_ref()?.ports.as_ref()?;
    let named = ports.iter().find(|p| {
        p.name
            .as_deref()
            .is_some_and(|n| n == "web" || n == "http-web" || n == "http" || n == "query")
    });
    if let Some(port) = named {
        return Some(port.port);
    }
    ports
        .iter()
        .find(|p| QUERY_PORTS.contains(&p.port))
        .map(|p| p.port)
}

/// Every Service that looks like it serves the Prometheus query API.
///
/// Matched on the well-known label first — a chart that sets
/// `app.kubernetes.io/name` is telling us outright — and on the name only as a
/// fallback, always minus [`NOT_A_QUERY_API`].
pub fn candidates(services: &[Service]) -> Vec<PrometheusCandidate> {
    let mut out: Vec<PrometheusCandidate> = Vec::new();
    for service in services {
        let name = service.metadata.name.clone().unwrap_or_default();
        let labelled = service
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("app.kubernetes.io/name"))
            .cloned()
            .unwrap_or_default();
        // The label names the component; the Service name is the release plus
        // the component, so both are tested against the same exclusions.
        let subject = if labelled.is_empty() { name.clone() } else { labelled };
        if NOT_A_QUERY_API.iter().any(|bad| name.contains(bad) || subject.contains(bad)) {
            continue;
        }
        let Some(flavour) = flavour_of(&subject).or_else(|| flavour_of(&name)) else {
            continue;
        };
        let Some(port) = query_port(service) else {
            continue;
        };
        out.push(PrometheusCandidate {
            namespace: service.metadata.namespace.clone().unwrap_or_default(),
            service: name,
            port,
            flavour,
        });
    }
    out.sort_by(|a, b| a.namespace.cmp(&b.namespace).then(a.service.cmp(&b.service)));
    out
}

/// Percent-encode one query-string value.
///
/// Hand-rolled because this crate has no URL dependency and needs exactly this
/// much. Everything outside the unreserved set is escaped — notably `+`, which
/// a decoder reads as a space, and the `{}"=~` a PromQL selector is made of.
pub fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len() * 2);
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Where the API server proxies a Service's query API.
///
/// Checked, because it goes into a path as it is: these come from a caller that
/// may be an agent, and a `/` in one would address something else altogether.
fn proxy_path(namespace: &str, service: &str, port: i32) -> Result<String, String> {
    check_name(namespace, NameRule::Label).map_err(|why| format!("not a namespace: {why}"))?;
    check_name(service, NameRule::Label).map_err(|why| format!("not a service name: {why}"))?;
    if !(1..=65_535).contains(&port) {
        return Err(format!("{port} is not a port"));
    }
    Ok(format!(
        "/api/v1/namespaces/{namespace}/services/{service}:{port}/proxy/api/v1"
    ))
}

/// The API server path that proxies one instant query to a Service.
pub fn instant_query_path(
    namespace: &str,
    service: &str,
    port: i32,
    query: &str,
) -> Result<String, String> {
    Ok(format!(
        "{}/query?query={}",
        proxy_path(namespace, service, port)?,
        encode_query(query)
    ))
}

/// One row of a query result: the labels that identify it, and its value.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Sample {
    pub labels: BTreeMap<String, String>,
    pub value: f64,
}

/// The result of a query response, whatever its type.
///
/// Prometheus reports its own failures in a 200 body (`status: "error"`), so
/// the status field is checked before the data — a caller that only looked at
/// the HTTP code would read a failed query as an empty result, which for a
/// topology means "no traffic" rather than "we could not ask".
fn checked_result(body: &Value) -> Result<&Vec<Value>, String> {
    match body.get("status").and_then(Value::as_str) {
        Some("success") => {}
        Some("error") => {
            let kind = body.get("errorType").and_then(Value::as_str).unwrap_or("error");
            let detail = body.get("error").and_then(Value::as_str).unwrap_or("no detail");
            return Err(format!("{kind}: {detail}"));
        }
        _ => return Err("not a Prometheus query response".into()),
    }
    body
        .pointer("/data/result")
        .and_then(Value::as_array)
        .ok_or_else(|| "query response carried no result".to_string())
}

/// The labels a result entry is identified by.
fn labels_of(entry: &Value) -> BTreeMap<String, String> {
    entry
        .get("metric")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
        .unwrap_or_default()
}

/// Read an instant-query response.
///
/// A sample's value arrives as a STRING, and one that will not parse is
/// dropped rather than defaulted: `NaN`, `+Inf` and `-Inf` are all legal there
/// and none of them is a rate worth drawing.
pub fn parse_instant(body: &Value) -> Result<Vec<Sample>, String> {
    let result = checked_result(body)?;
    // A scalar — `time()`, or a vector reduced to one number — arrives as
    // `[ts, "value"]` in `result` directly. Read as a vector, its two elements
    // were skipped as malformed entries and a real answer came back as an
    // empty, successful one. Anything that is not a vector or a scalar is a
    // range or a string, which an INSTANT query was not asked for.
    match body.pointer("/data/resultType").and_then(Value::as_str) {
        Some("vector") | None => {}
        Some("scalar") => {
            let value = result
                .get(1)
                .and_then(Value::as_str)
                .and_then(|raw| raw.parse::<f64>().ok())
                .filter(|v| v.is_finite());
            return Ok(value
                .map(|value| Sample { labels: BTreeMap::new(), value })
                .into_iter()
                .collect());
        }
        Some(other) => return Err(format!("unsupported result type `{other}` for an instant query")),
    }
    let mut out = Vec::with_capacity(result.len());
    for entry in result {
        // `[ <unix seconds>, "<value>" ]` — the timestamp is not kept: an
        // instant query is answered as of now, and a caller that wanted a
        // series would have asked for a range.
        let Some(raw) = entry.pointer("/value/1").and_then(Value::as_str) else {
            continue;
        };
        let Ok(value) = raw.parse::<f64>() else {
            continue;
        };
        if !value.is_finite() {
            continue;
        }
        out.push(Sample {
            labels: labels_of(entry),
            value,
        });
    }
    Ok(out)
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DiscoverIn {
    pub context: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DiscoverOut {
    /// Every Service that looks like a query API. Empty is an ordinary answer:
    /// most clusters do not run one, and every caller works without it.
    pub candidates: Vec<PrometheusCandidate>,
}

/// `k8s.prometheusDiscover` — find a metrics backend the cluster already runs.
pub fn prometheus_discover_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<DiscoverIn, DiscoverOut, _, _>(
        "k8s.prometheusDiscover",
        "find a Prometheus-compatible query API running in the cluster",
        Annotations::READ_ONLY,
        move |input: DiscoverIn| {
            let cache = cache.clone();
            async move {
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                // Every namespace: a monitoring stack is rarely in the one a
                // reader happens to be looking at.
                let api: Api<Service> = Api::all(client);
                let list = tokio::time::timeout(request_timeout(), api.list(&ListParams::default()))
                    .await
                    .map_err(|_| CapabilityError::Handler("list services timed out".into()))?
                    .map_err(|e| CapabilityError::Handler(e.to_string()))?;
                Ok(DiscoverOut {
                    candidates: candidates(&list.items),
                })
            }
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueryIn {
    pub context: String,
    /// Where the query API is, as [`prometheus_discover_capability`] reported
    /// it. Passed rather than rediscovered so a reader can point at one srelens
    /// did not find, and so a screen does not list every Service on every read.
    pub namespace: String,
    pub service: String,
    pub port: i32,
    /// PromQL, sent as an instant query.
    pub query: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct QueryOut {
    pub series: Vec<Sample>,
}

/// One instant query, for a caller that already holds a client.
///
/// The capability below is this plus argument plumbing; [`crate::topology`]
/// calls it directly rather than going back out through the registry, because
/// it is already inside a handler with a client in hand.
pub async fn instant_query(
    client: &kube::Client,
    namespace: &str,
    service: &str,
    port: i32,
    query: &str,
) -> Result<Vec<Sample>, String> {
    parse_instant(&proxied(client, &instant_query_path(namespace, service, port, query)?).await?)
}

/// One GET through the API server's proxy.
async fn proxied(client: &kube::Client, path: &str) -> Result<Value, String> {
    let req = Request::get(path)
        .body(Vec::new())
        .map_err(|e| e.to_string())?;
    tokio::time::timeout(request_timeout(), client.request(req))
        .await
        .map_err(|_| "prometheus query timed out".to_string())?
        .map_err(|e| e.to_string())
}

/// `k8s.prometheusQuery` — one PromQL instant query, proxied through the API
/// server.
pub fn prometheus_query_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<QueryIn, QueryOut, _, _>(
        "k8s.prometheusQuery",
        "run a PromQL instant query against an in-cluster Prometheus",
        Annotations::READ_ONLY,
        move |input: QueryIn| {
            let cache = cache.clone();
            async move {
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let series = instant_query(
                    &client,
                    &input.namespace,
                    &input.service,
                    input.port,
                    &input.query,
                )
                .await
                .map_err(CapabilityError::Handler)?;
                Ok(QueryOut { series })
            }
        },
    )
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct QueryRangeIn {
    pub context: String,
    /// Where the query API is, as for `k8s.prometheusQuery`.
    pub namespace: String,
    pub service: String,
    pub port: i32,
    /// PromQL, evaluated once for every step of the range.
    pub query: String,
    /// The first moment, in Unix seconds.
    pub start: i64,
    /// The last moment, in Unix seconds.
    pub end: i64,
    /// Seconds between points. At most 11000 points fit in one range.
    pub step: i64,
}

/// One moment of a series.
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct Point {
    /// Unix milliseconds, which is what a chart's time axis is drawn in.
    pub at: i64,
    pub value: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
pub struct RangeSeries {
    pub labels: BTreeMap<String, String>,
    /// Oldest first. A step with no value is absent, not zero.
    pub points: Vec<Point>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct QueryRangeOut {
    pub series: Vec<RangeSeries>,
}

/// The most points Prometheus answers for one series.
const MAX_POINTS: i64 = 11_000;

/// Refuse a range Prometheus would, before it is sent: its own reason is in a
/// 400 body, which the API server's proxy does not reliably pass on.
fn check_range(start: i64, end: i64, step: i64) -> Result<(), String> {
    if step <= 0 {
        return Err("step must be at least one second".into());
    }
    if start >= end {
        return Err("start must be before end".into());
    }
    if end.saturating_sub(start) / step >= MAX_POINTS {
        return Err(format!(
            "that range has more than {MAX_POINTS} points; use a longer step"
        ));
    }
    Ok(())
}

/// The API server path that proxies one range query to a Service.
fn range_query_path(input: &QueryRangeIn) -> Result<String, String> {
    Ok(format!(
        "{}/query_range?query={}&start={}&end={}&step={}",
        proxy_path(&input.namespace, &input.service, input.port)?,
        encode_query(&input.query),
        input.start,
        input.end,
        input.step,
    ))
}

/// Read a range-query response. Values that are no finite number are dropped,
/// as [`parse_instant`] drops them, and leave a gap.
fn parse_range(body: &Value) -> Result<Vec<RangeSeries>, String> {
    let result = checked_result(body)?;
    if let Some(other) = body
        .pointer("/data/resultType")
        .and_then(Value::as_str)
        .filter(|kind| *kind != "matrix")
    {
        return Err(format!("unsupported result type `{other}` for a range query"));
    }
    Ok(result
        .iter()
        .map(|entry| RangeSeries {
            labels: labels_of(entry),
            points: entry
                .get("values")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|point| {
                    let at = point.get(0)?.as_f64()?;
                    let value = point.get(1)?.as_str()?.parse::<f64>().ok()?;
                    value.is_finite().then_some(Point {
                        at: (at * 1000.0).round() as i64,
                        value,
                    })
                })
                .collect(),
        })
        .collect())
}

/// `k8s.prometheusQueryRange` — one PromQL query over a stretch of time,
/// proxied through the API server.
pub fn prometheus_query_range_capability(cache: Arc<ClientCache>) -> Capability {
    Capability::typed::<QueryRangeIn, QueryRangeOut, _, _>(
        "k8s.prometheusQueryRange",
        "run a PromQL query over a range of time against an in-cluster Prometheus",
        Annotations::READ_ONLY,
        move |input: QueryRangeIn| {
            let cache = cache.clone();
            async move {
                check_range(input.start, input.end, input.step).map_err(CapabilityError::Handler)?;
                let path = range_query_path(&input).map_err(CapabilityError::Handler)?;
                let client = cache
                    .get(&input.context)
                    .await
                    .map_err(CapabilityError::Handler)?;
                let body = proxied(&client, &path)
                    .await
                    .map_err(CapabilityError::Handler)?;
                Ok(QueryRangeOut {
                    series: parse_range(&body).map_err(CapabilityError::Handler)?,
                })
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{ServicePort, ServiceSpec};
    use kube::core::ObjectMeta;
    use serde_json::json;
    use std::path::PathBuf;

    fn service(namespace: &str, name: &str, labels: &[(&str, &str)], ports: &[(&str, i32)]) -> Service {
        Service {
            metadata: ObjectMeta {
                name: Some(name.into()),
                namespace: Some(namespace.into()),
                labels: if labels.is_empty() {
                    None
                } else {
                    Some(labels.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect())
                },
                ..Default::default()
            },
            spec: Some(ServiceSpec {
                ports: Some(
                    ports
                        .iter()
                        .map(|(name, port)| ServicePort {
                            name: (!name.is_empty()).then(|| (*name).to_string()),
                            port: *port,
                            ..Default::default()
                        })
                        .collect(),
                ),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn capabilities_have_expected_ids() {
        let cache = ClientCache::new(PathBuf::from("/x"));
        let discover = prometheus_discover_capability(cache.clone());
        assert_eq!(discover.id, "k8s.prometheusDiscover");
        assert!(discover.annotations.read_only);
        let query = prometheus_query_capability(cache.clone());
        assert_eq!(query.id, "k8s.prometheusQuery");
        assert!(query.annotations.read_only);
        let range = prometheus_query_range_capability(cache);
        assert_eq!(range.id, "k8s.prometheusQueryRange");
        assert!(range.annotations.read_only);
    }

    #[test]
    fn what_discovery_returns_is_what_a_query_accepts() {
        // The bug this pins: a candidate carried `name` while the query input
        // wanted `service`, so the screen passing one straight to the other got
        // `invalid input: missing field "service"` on every graph. Neither the
        // compiler nor a mocked screen test could see it — the two sides only
        // meet as JSON, across an IPC boundary.
        //
        // Serialised and then deserialised as the other type, which is exactly
        // the trip the value makes.
        let found = candidates(&[service(
            "monitoring",
            "prometheus",
            &[("app.kubernetes.io/name", "prometheus")],
            &[("web", 9090)],
        )]);
        let json = serde_json::to_value(&found[0]).unwrap();
        let source: crate::topology::PrometheusSource =
            serde_json::from_value(json).expect("a candidate must address a query");
        assert_eq!(source.namespace, "monitoring");
        assert_eq!(source.service, "prometheus");
        assert_eq!(source.port, 9090);
    }

    #[test]
    fn finds_a_prometheus_by_its_well_known_label() {
        let found = candidates(&[service(
            "monitoring",
            "kube-prometheus-stack-prometheus",
            &[("app.kubernetes.io/name", "prometheus")],
            &[("http-web", 9090)],
        )]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].namespace, "monitoring");
        assert_eq!(found[0].port, 9090);
        assert_eq!(found[0].flavour, Flavour::Prometheus);
    }

    #[test]
    fn refuses_the_things_that_sit_beside_a_prometheus() {
        // Every one of these is real and none serves the query API. Pointing a
        // query at one fails in a way that reads like an outage rather than
        // like the wrong address.
        let found = candidates(&[
            service("monitoring", "prometheus-operator", &[], &[("http", 8080)]),
            service("monitoring", "prometheus-node-exporter", &[], &[("metrics", 9100)]),
            service("monitoring", "prometheus-kube-state-metrics", &[], &[("http", 8080)]),
            service("monitoring", "alertmanager-operated", &[], &[("web", 9093)]),
            service("monitoring", "prometheus-pushgateway", &[], &[("http", 9091)]),
            service("monitoring", "prometheus-adapter", &[], &[("https", 443)]),
        ]);
        assert_eq!(found, vec![], "none of these answers PromQL");
    }

    #[test]
    fn only_the_query_layer_of_a_thanos_or_mimir_counts() {
        // A sidecar, a compactor and a store gateway all carry the name and
        // none of them answers a query.
        let found = candidates(&[
            service("monitoring", "thanos-query", &[], &[("http", 10902)]),
            service("monitoring", "thanos-store", &[], &[("http", 10902)]),
            service("monitoring", "thanos-compactor", &[], &[("http", 10902)]),
            service("monitoring", "mimir-query-frontend", &[], &[("http", 8080)]),
            service("monitoring", "mimir-ingester", &[], &[("http", 8080)]),
        ]);
        assert_eq!(
            found.iter().map(|c| c.service.as_str()).collect::<Vec<_>>(),
            vec!["mimir-query-frontend", "thanos-query"],
        );
    }

    #[test]
    fn prefers_a_named_port_over_a_well_known_number() {
        // A chart that renamed its port is likelier to have moved it than to
        // have kept 9090 beside it.
        let found = candidates(&[service(
            "monitoring",
            "prometheus",
            &[],
            &[("metrics", 9090), ("web", 9999)],
        )]);
        assert_eq!(found[0].port, 9999);
    }

    #[test]
    fn a_prometheus_on_no_recognisable_port_is_not_offered() {
        // Better nothing than a guess: a wrong port fails as a timeout, which
        // is the least legible failure there is.
        assert_eq!(candidates(&[service("m", "prometheus", &[], &[("", 1234)])]), vec![]);
    }

    #[test]
    fn a_query_is_encoded_so_a_selector_survives_the_round_trip() {
        // `+` is the one that bites: a decoder reads it as a space, so a
        // `[5m]` rate with a `+` anywhere in it comes back as a different
        // query. The braces and quotes of a selector matter just as much.
        let encoded = encode_query("sum(rate(istio_requests_total{code=~\"5..\"}[5m]))");
        assert!(!encoded.contains('+'));
        assert!(!encoded.contains('{'));
        assert!(!encoded.contains('"'));
        assert_eq!(encode_query("a b"), "a%20b");
        assert_eq!(encode_query("up"), "up");
    }

    #[test]
    fn the_path_proxies_through_the_api_server() {
        // Not a port-forward: this runs on the connection and credentials
        // srelens already has, and leaves nothing behind.
        let path = instant_query_path("monitoring", "prometheus", 9090, "up").unwrap();
        assert_eq!(
            path,
            "/api/v1/namespaces/monitoring/services/prometheus:9090/proxy/api/v1/query?query=up"
        );
    }

    #[test]
    fn reads_labels_and_values_out_of_a_result() {
        let body = json!({
            "status": "success",
            "data": {
                "resultType": "vector",
                "result": [{
                    "metric": { "source_workload": "checkout", "destination_service_name": "payments" },
                    "value": [1710000000.0, "41.2"]
                }]
            }
        });
        let series = parse_instant(&body).unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].value, 41.2);
        assert_eq!(series[0].labels["source_workload"], "checkout");
    }

    #[test]
    fn a_failed_query_is_an_error_and_not_an_empty_result() {
        // Prometheus reports its own failures in a 200 body. Reading one as an
        // empty vector would tell a topology screen there is no traffic, which
        // is a confident false statement rather than a missing answer.
        let body = json!({ "status": "error", "errorType": "bad_data", "error": "parse error" });
        let err = parse_instant(&body).unwrap_err();
        assert!(err.contains("bad_data"), "{err}");
        assert!(err.contains("parse error"), "{err}");
        assert!(parse_instant(&json!({ "hello": "world" })).is_err());
    }

    #[test]
    fn a_range_is_read_from_the_payload_the_window_sends() {
        // `prometheusQueryRange` in packages/core sends exactly this.
        let input: QueryRangeIn = serde_json::from_value(json!({
            "context": "dev", "namespace": "monitoring", "service": "prometheus", "port": 9090,
            "query": "up", "start": 1_710_000_000, "end": 1_710_003_600, "step": 30
        }))
        .unwrap();
        assert_eq!(
            range_query_path(&input).unwrap(),
            "/api/v1/namespaces/monitoring/services/prometheus:9090/proxy/api/v1/query_range?query=up&start=1710000000&end=1710003600&step=30"
        );
    }

    #[test]
    fn an_address_that_is_no_service_is_refused_before_it_reaches_a_path() {
        // These arrive from agents too. A slash would leave the Service proxy
        // for any other path of the API server, under the reader's own rights.
        assert!(proxy_path("monitoring", "prometheus", 9090).is_ok());
        for bad in ["", "a/b", "../secrets", "a?b", "a#b", "a%2Fb", "a:b", "A"] {
            let namespace = proxy_path(bad, "prometheus", 9090).unwrap_err();
            assert!(namespace.contains("namespace"), "{bad}: {namespace}");
            let service = proxy_path("monitoring", bad, 9090).unwrap_err();
            assert!(service.contains("service"), "{bad}: {service}");
        }
        for port in [0, -1, 65_536] {
            assert!(proxy_path("monitoring", "prometheus", port).unwrap_err().contains("port"));
        }
        assert!(instant_query_path("a/b", "prometheus", 9090, "up").is_err());
    }

    #[test]
    fn a_range_that_asks_for_nothing_or_too_much_is_refused_before_it_is_sent() {
        let ask = |start: i64, end: i64, step: i64| check_range(start, end, step);
        assert!(ask(100, 200, 10).is_ok());
        assert!(ask(200, 100, 10).unwrap_err().contains("start"));
        assert!(ask(100, 200, 0).unwrap_err().contains("step"));
        assert!(ask(100, 200, -5).unwrap_err().contains("step"));
        // Prometheus' own ceiling, said here because a proxy may not pass its reason on.
        assert!(ask(0, 11_001, 1).unwrap_err().contains("11000"));
        assert!(ask(i64::MIN, i64::MAX, 1).is_err(), "must not overflow");
    }

    #[test]
    fn reads_the_points_of_a_range_in_milliseconds_and_drops_the_ones_that_are_no_number() {
        let body = json!({
            "status": "success",
            "data": { "resultType": "matrix", "result": [{
                "metric": { "pod": "web-0" },
                "values": [[1710000000, "0.5"], [1710000030.5, "NaN"], [1710000060.25, "0.75"]]
            }] }
        });
        let series = parse_range(&body).unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].labels["pod"], "web-0");
        assert_eq!(
            series[0].points,
            vec![
                Point { at: 1_710_000_000_000, value: 0.5 },
                Point { at: 1_710_000_060_250, value: 0.75 },
            ]
        );
    }

    #[test]
    fn a_failed_range_is_an_error_and_so_is_an_answer_of_another_shape() {
        let failed = json!({ "status": "error", "errorType": "bad_data", "error": "parse error" });
        assert!(parse_range(&failed).unwrap_err().contains("parse error"));
        let vector = json!({ "status": "success", "data": { "resultType": "vector", "result": [] } });
        assert!(parse_range(&vector).unwrap_err().contains("vector"));
        let empty = json!({ "status": "success", "data": { "resultType": "matrix", "result": [] } });
        assert_eq!(parse_range(&empty).unwrap(), vec![]);
    }

    #[test]
    fn values_that_are_not_finite_are_dropped_rather_than_defaulted() {
        // `NaN` and `+Inf` are legal in a result and neither is a rate worth
        // drawing; zero would be a number the cluster never reported.
        let body = json!({
            "status": "success",
            "data": { "result": [
                { "metric": {}, "value": [1.0, "NaN"] },
                { "metric": {}, "value": [1.0, "+Inf"] },
                { "metric": {}, "value": [1.0, "not-a-number"] },
                { "metric": {}, "value": [1.0, "7"] }
            ]}
        });
        let series = parse_instant(&body).unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].value, 7.0);
    }
}
