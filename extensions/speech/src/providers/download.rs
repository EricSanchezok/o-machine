// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use reqwest::Url;

const RESULT_PREFIX: &str = "dashscope-result-";
const REGION_PREFIX: &str = "oss-cn-";
const ROOT_DOMAIN: &str = "aliyuncs.com";

fn valid_label_suffix(suffix: &str) -> bool {
    !suffix.is_empty()
        && suffix.len() <= 32
        && !suffix.starts_with('-')
        && !suffix.ends_with('-')
        && suffix
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_dashscope_result_host(host: &str) -> bool {
    let Some((bucket, rest)) = host.split_once('.') else {
        return false;
    };
    let Some((region, domain)) = rest.split_once('.') else {
        return false;
    };
    domain == ROOT_DOMAIN
        && bucket
            .strip_prefix(RESULT_PREFIX)
            .is_some_and(valid_label_suffix)
        && region
            .strip_prefix(REGION_PREFIX)
            .is_some_and(valid_label_suffix)
}

pub(crate) fn trusted_download(location: &str) -> Option<Url> {
    let mut url = Url::parse(location).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.host_str().is_some_and(is_dashscope_result_host)
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || !std::path::Path::new(url.path())
            .extension()
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case("wav"))
    {
        return None;
    }
    url.set_scheme("https").ok()?;
    Some(url)
}
