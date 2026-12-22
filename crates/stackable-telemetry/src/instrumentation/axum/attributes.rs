//! Conversion of HTTP requests and responses into the attribute values defined by the
//! [HTTP semantic conventions][1].
//!
//! [`TraceLayer`](super::TraceLayer) reads the values for its spans and its
//! `http.server.request.duration` metric through [`RequestExt`], which uses these
//! functions, so both have the same method, scheme, route and protocol version for a request.
//!
//! [1]: https://opentelemetry.io/docs/specs/semconv/http/
use axum::{
    extract::Request,
    http::{
        HeaderMap, StatusCode, Version,
        header::{FORWARDED, HeaderName},
    },
};
// Not taken from `axum::http`, because axum accepts `http` versions without `Method::QUERY`.
use http::Method;
use opentelemetry::KeyValue;
use opentelemetry_semantic_conventions::attribute::{
    ERROR_TYPE, HTTP_REQUEST_METHOD, HTTP_RESPONSE_STATUS_CODE, HTTP_ROUTE,
    NETWORK_PROTOCOL_VERSION, URL_SCHEME,
};

use super::RequestExt;

/// The value recorded for an HTTP method the conventions do not list as known.
///
/// The [HTTP semantic conventions][1] make `http.request.method` a required attribute and
/// prescribe `_OTHER` for any method outside the known set, so the attribute is never left out.
/// It also keeps the attribute's values bounded, because a client can send any method name.
///
/// [1]: https://opentelemetry.io/docs/specs/semconv/http/http-spans/
pub(crate) const OTHER_METHOD: &str = "_OTHER";

/// The method part of a span name for a request whose method is [`OTHER_METHOD`].
const OTHER_METHOD_SPAN_NAME: &str = "HTTP";

/// The `error.type` recorded for a request whose future was dropped before it produced a response.
pub(crate) const CANCELLED_ERROR_TYPE: &str = "cancelled";

const X_FORWARDED_PROTO: HeaderName = HeaderName::from_static("x-forwarded-proto");

/// Returns the `http.request.method` value: the method name for the methods the conventions list
/// as known, [`OTHER_METHOD`] for any other, so that a client cannot create unbounded attribute
/// values.
pub(crate) fn http_request_method(method: &Method) -> &'static str {
    match *method {
        Method::CONNECT => "CONNECT",
        Method::DELETE => "DELETE",
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::OPTIONS => "OPTIONS",
        Method::PATCH => "PATCH",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::TRACE => "TRACE",
        Method::QUERY => "QUERY",
        _ => OTHER_METHOD,
    }
}

/// Returns the `network.protocol.version` value, or [`None`] for a version the conventions name
/// no value for.
pub(crate) fn network_protocol_version(version: Version) -> Option<&'static str> {
    match version {
        Version::HTTP_09 => Some("0.9"),
        Version::HTTP_10 => Some("1.0"),
        Version::HTTP_11 => Some("1.1"),
        Version::HTTP_2 => Some("2"),
        Version::HTTP_3 => Some("3"),
        _ => None,
    }
}

/// Returns the scheme of the original client request from the `Forwarded` (`proto=`) or the
/// `X-Forwarded-Proto` header.
///
/// A client can set these headers itself, so only `http` and `https` are accepted to avoid
/// complicated sanitization.
/// Priority: `Forwarded` > `x-forwarded-proto`.
pub(crate) fn forwarded_url_scheme(headers: &HeaderMap) -> Option<&'static str> {
    let proto = forwarded_proto(headers).or_else(|| first_value(headers, X_FORWARDED_PROTO))?;
    known_url_scheme(proto)
}

/// Returns the `proto` parameter of the first element of the `Forwarded` header.
fn forwarded_proto(headers: &HeaderMap) -> Option<&str> {
    let first_element = first_value(headers, FORWARDED)?;
    first_element.split(';').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("proto")
            .then(|| value.trim().trim_matches('"'))
    })
}

/// Returns the first comma-separated value of the header `name`.
fn first_value(headers: &HeaderMap, name: HeaderName) -> Option<&str> {
    let value = headers.get(name)?.to_str().ok()?;
    value.split(',').next().map(str::trim)
}

fn known_url_scheme(scheme: &str) -> Option<&'static str> {
    if scheme.eq_ignore_ascii_case("https") {
        Some("https")
    } else if scheme.eq_ignore_ascii_case("http") {
        Some("http")
    } else {
        None
    }
}

/// Returns the span name the conventions define for a server request: `{method} {http.route}`, or
/// `{method}` without a route, where `method` is the value of [`http_request_method`] and
/// [`OTHER_METHOD`] is written as `HTTP`.
pub(crate) fn span_name(method: &str, route: Option<&str>) -> String {
    let method = if method == OTHER_METHOD {
        OTHER_METHOD_SPAN_NAME
    } else {
        method
    };

    match route {
        Some(route) => format!("{method} {route}"),
        None => method.to_owned(),
    }
}

/// How a request ended, which decides the status and `error.type` attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RequestOutcome {
    /// The server produced a response with this status.
    Response(StatusCode),

    /// The inner service failed before a response existed. The value is the `error.type`, by
    /// convention the type name of the error.
    ///
    /// [`std::any::type_name`] does not guarantee a stable output, so a compiler update can change
    /// these values.
    Failed(&'static str),

    /// The future was dropped before it produced a response, for example because the client gave
    /// up. Recorded with [`CANCELLED_ERROR_TYPE`] and no status code.
    Cancelled,
}

/// The attributes of a request that the `http.server.request.duration` metric has, taken when the
/// request arrives, because the request itself moves into the inner service.
///
/// It contains only attributes the conventions list for the metric, which excludes client
/// addresses, headers and the raw URL. [`ServerRequestAttributes::from_request`] reads them through
/// [`RequestExt`], the same source the span uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ServerRequestAttributes {
    method: &'static str,
    scheme: &'static str,
    route: Option<String>,
    protocol_version: Option<&'static str>,
}

impl ServerRequestAttributes {
    pub(crate) fn from_request(request: &Request) -> Self {
        Self {
            method: request.http_request_method(),
            scheme: request.url_scheme(),
            route: request.http_route().map(str::to_owned),
            protocol_version: request.network_protocol_version(),
        }
    }

    /// Returns the metric attributes, completed with the status or error of `outcome`.
    pub(crate) fn into_key_values(self, outcome: RequestOutcome) -> Vec<KeyValue> {
        let mut attributes = vec![
            KeyValue::new(HTTP_REQUEST_METHOD, self.method),
            KeyValue::new(URL_SCHEME, self.scheme),
        ];
        if let Some(route) = self.route {
            attributes.push(KeyValue::new(HTTP_ROUTE, route));
        }
        if let Some(protocol_version) = self.protocol_version {
            attributes.push(KeyValue::new(NETWORK_PROTOCOL_VERSION, protocol_version));
        }
        match outcome {
            RequestOutcome::Response(status) => {
                attributes.push(KeyValue::new(
                    HTTP_RESPONSE_STATUS_CODE,
                    i64::from(status.as_u16()),
                ));
                // The conventions only treat server errors as failures, not client errors.
                if status.is_server_error() {
                    attributes.push(KeyValue::new(ERROR_TYPE, status.as_u16().to_string()));
                }
            }
            RequestOutcome::Failed(error_type) => {
                attributes.push(KeyValue::new(ERROR_TYPE, error_type));
            }
            RequestOutcome::Cancelled => {
                attributes.push(KeyValue::new(ERROR_TYPE, CANCELLED_ERROR_TYPE));
            }
        }
        attributes
    }
}

#[cfg(test)]
mod test {
    use axum::body::Body;
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn known_methods_keep_their_name(
        #[values(
            "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "QUERY", "TRACE"
        )]
        name: &str,
    ) {
        let method = Method::from_bytes(name.as_bytes()).expect("valid method");
        assert_eq!(http_request_method(&method), name);
    }

    #[rstest]
    fn unknown_methods_are_other(#[values("BREW", "PROPFIND", "get")] name: &str) {
        let method = Method::from_bytes(name.as_bytes()).expect("valid method");
        assert_eq!(http_request_method(&method), OTHER_METHOD);
    }

    #[rstest]
    #[case(Version::HTTP_09, "0.9")]
    #[case(Version::HTTP_10, "1.0")]
    #[case(Version::HTTP_11, "1.1")]
    #[case(Version::HTTP_2, "2")]
    #[case(Version::HTTP_3, "3")]
    fn protocol_versions_follow_the_conventions(#[case] version: Version, #[case] expected: &str) {
        assert_eq!(network_protocol_version(version), Some(expected));
    }

    #[rstest]
    #[case("GET", Some("/objects/{id}"), "GET /objects/{id}")]
    #[case("POST", None, "POST")]
    #[case(OTHER_METHOD, Some("/objects/{id}"), "HTTP /objects/{id}")]
    #[case(OTHER_METHOD, None, "HTTP")]
    fn span_name_follows_the_conventions(
        #[case] method: &str,
        #[case] route: Option<&str>,
        #[case] expected: &str,
    ) {
        assert_eq!(span_name(method, route), expected);
    }

    #[test]
    fn attributes_from_origin_form_request() {
        let request = Request::builder()
            .uri("/objects/42?token=secret")
            .version(Version::HTTP_11)
            .body(Body::empty())
            .expect("valid request");

        let attributes = ServerRequestAttributes::from_request(&request);

        assert_eq!(
            attributes,
            ServerRequestAttributes {
                method: "GET",
                scheme: "http",
                route: None,
                protocol_version: Some("1.1"),
            }
        );
    }

    #[rstest]
    #[case::x_forwarded_proto(&[("x-forwarded-proto", "https")], Some("https"))]
    #[case::x_forwarded_proto_list(&[("x-forwarded-proto", "HTTPS, http")], Some("https"))]
    #[case::forwarded(&[("forwarded", "for=192.0.2.1;proto=https")], Some("https"))]
    #[case::forwarded_quoted(&[("forwarded", "proto=\"http\";by=proxy")], Some("http"))]
    #[case::forwarded_first_element(
        &[("forwarded", "proto=https, proto=http")],
        Some("https")
    )]
    #[case::forwarded_wins(
        &[("forwarded", "proto=http"), ("x-forwarded-proto", "https")],
        Some("http")
    )]
    #[case::unknown_forwarded_proto_wins(
        &[("forwarded", "proto=gopher"), ("x-forwarded-proto", "https")],
        None
    )]
    #[case::forwarded_without_proto_falls_back(
        &[("forwarded", "for=192.0.2.60"), ("x-forwarded-proto", "https")],
        Some("https")
    )]
    #[case::unknown_scheme_ignored(&[("x-forwarded-proto", "gopher")], None)]
    #[case::no_header(&[], None)]
    fn forwarded_url_scheme_is_bounded(
        #[case] headers: &[(&str, &str)],
        #[case] expected: Option<&str>,
    ) {
        let headers = headers
            .iter()
            .map(|(name, value)| {
                (
                    name.parse::<HeaderName>().expect("valid header name"),
                    value.parse().expect("valid header value"),
                )
            })
            .collect();

        assert_eq!(forwarded_url_scheme(&headers), expected);
    }

    #[rstest]
    #[case(RequestOutcome::Response(StatusCode::OK), Some("200"), None)]
    #[case(RequestOutcome::Response(StatusCode::NOT_FOUND), Some("404"), None)]
    #[case(
        RequestOutcome::Response(StatusCode::SERVICE_UNAVAILABLE),
        Some("503"),
        Some("503")
    )]
    #[case(
        RequestOutcome::Failed("std::io::error::Error"),
        None,
        Some("std::io::error::Error")
    )]
    fn key_values_follow_the_outcome(
        #[case] outcome: RequestOutcome,
        #[case] expected_status: Option<&str>,
        #[case] expected_error_type: Option<&str>,
    ) {
        let attributes = ServerRequestAttributes {
            method: "POST",
            scheme: "http",
            route: Some("/objects/{id}".to_owned()),
            protocol_version: Some("2"),
        };

        let key_values = attributes.into_key_values(outcome);
        let value = |key: &str| {
            key_values
                .iter()
                .find(|kv| kv.key.as_str() == key)
                .map(|kv| kv.value.to_string())
        };

        assert_eq!(value(HTTP_RESPONSE_STATUS_CODE).as_deref(), expected_status);
        assert_eq!(value(ERROR_TYPE).as_deref(), expected_error_type);
        assert_eq!(value(HTTP_ROUTE).as_deref(), Some("/objects/{id}"));
        assert_eq!(value(NETWORK_PROTOCOL_VERSION).as_deref(), Some("2"));
    }
}
