//! Telling a misspelled setting from a variable Kubernetes adds.

/// Whether the environment variable `name` is one Kubernetes adds to a
/// pod for a Service, judged by all the variable `names` there are.
///
/// Every pod gets variables for each Service of its namespace, named after
/// the Service: with one named `rda-rest`, `RDA_REST_SERVICE_HOST`,
/// `RDA_REST_PORT` and others. They look like settings of RDA, which
/// refuses settings it does not know.
///
/// A name counts only when its Service is there, that is, when the
/// `<SERVICE>_SERVICE_HOST` it belongs to is among `names`: a misspelled
/// setting that ends in `_PORT` is still found.
// kubernetes: concepts/services-networking/service, "Environment
// variables": {SVCNAME}_SERVICE_HOST and {SVCNAME}_SERVICE_PORT, a
// {SVCNAME}_SERVICE_PORT_{PORTNAME} per named port, and the variables of
// Docker's legacy container links.
#[doc(hidden)]
#[must_use]
pub fn is_service_link<'a>(name: &str, names: impl IntoIterator<Item = &'a str>) -> bool {
    names
        .into_iter()
        .filter_map(|host| host.strip_suffix("_SERVICE_HOST"))
        .filter_map(|service| name.strip_prefix(service))
        .any(is_link_suffix)
}

/// Whether `suffix` is what follows the Service's name in a variable.
fn is_link_suffix(suffix: &str) -> bool {
    if matches!(suffix, "_SERVICE_HOST" | "_SERVICE_PORT" | "_PORT")
        || suffix.starts_with("_SERVICE_PORT_")
    {
        return true;
    }
    // `_PORT_8080_TCP`, and that with `_PROTO`, `_PORT` or `_ADDR`.
    let Some((port, rest)) = suffix
        .strip_prefix("_PORT_")
        .and_then(|rest| rest.split_once('_'))
    else {
        return false;
    };
    let (protocol, part) = match rest.split_once('_') {
        Some((protocol, part)) => (protocol, Some(part)),
        None => (rest, None),
    };
    !port.is_empty()
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && matches!(protocol, "TCP" | "UDP" | "SCTP")
        && matches!(part, None | Some("PROTO" | "PORT" | "ADDR"))
}

#[cfg(test)]
mod tests {
    use super::is_service_link;

    #[test]
    fn only_the_variables_of_a_service_that_is_there_count() {
        let names = ["PATH", "RDA_REST_SERVICE_HOST"];
        for link in [
            "RDA_REST_SERVICE_HOST",
            "RDA_REST_SERVICE_PORT",
            "RDA_REST_SERVICE_PORT_HTTP",
            "RDA_REST_PORT",
            "RDA_REST_PORT_8080_TCP",
            "RDA_REST_PORT_53_UDP_ADDR",
        ] {
            assert!(is_service_link(link, names), "{link}");
            assert!(!is_service_link(link, ["PATH"]), "{link}");
        }
        for other in [
            "RDA_REST",
            "RDA_REST_POTR",
            "RDA_REST_PORT_",
            "RDA_REST_PORT_HTTP_TCP",
            "RDA_REST_PORT_80_TCP_X",
            "RDA_TOKNE",
        ] {
            assert!(!is_service_link(other, names), "{other}");
        }
    }
}
