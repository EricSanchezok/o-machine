// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use reqwest::Url;
const RESULT_HOST: &str = "dashscope-result-bj.oss-cn-beijing.aliyuncs.com";
pub(crate) fn trusted_download(location: &str) -> Option<Url> {
    let mut url = Url::parse(location).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str() != Some(RESULT_HOST)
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
