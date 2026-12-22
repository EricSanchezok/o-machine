// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use proto::event::{BlobData, Part};
use proto::presentation::{
    MAX_PRESENTATION_ASSETS, MAX_PRESENTATION_BYTES, MAX_PRESENTATION_DEPTH,
    MAX_PRESENTATION_FORMAT_LEN, MAX_PRESENTATION_FORMATS_HEADER_BYTES, PRESENTATION_MIME,
};
use proto::{BlobId, Map, Presentation, PresentationDocument, PresentationFormats, Value};
use serde_json::json;

use crate::TestResult;

fn document() -> PresentationDocument {
    PresentationDocument {
        version: 1,
        format: "json-render".into(),
        assets: Vec::new(),
        content: Map::from_iter([("title".into(), json!("费用"))]),
    }
}

#[test]
fn forwarding_keeps_the_document_out_of_messages_and_requires_real_text() -> TestResult {
    let id = format!("sha256:{}", "d".repeat(64));
    let reference = Presentation {
        version: 1,
        format: "json-render".into(),
        blob_id: BlobId::new(&id)?,
    };
    let part = reference.clone().into_part();
    assert_eq!(
        serde_json::to_value(&part)?,
        json!({
            "type":"data","kind":"presentation","payload":{"version":1,"format":"json-render","blob_id":id}
        })
    );
    assert_eq!(
        Presentation::from_message(&[part.clone(), Part::text("费用")])?,
        Some(reference)
    );
    assert!(Presentation::from_message(&[part.clone(), Part::text("  ")]).is_err());
    assert!(Presentation::from_message(&[Part::text("summary"), part.clone(), part]).is_err());
    Ok(())
}

#[test]
fn formats_fail_closed_only_for_reserved_parts() -> TestResult {
    let formats = "json-render,chart".parse::<PresentationFormats>()?;
    let id = format!("sha256:{}", "a".repeat(64));
    let part = |version, format| {
        Part::data(
            "presentation",
            json!({"version":version,"format":format,"blob_id":id}),
        )
    };
    let text = Part::text("Summary");
    let compatible = [text.clone(), part(1, "chart")];
    assert!(!formats.needs_fallback(&compatible));
    assert!(PresentationFormats::default().needs_fallback(&compatible));
    assert!(formats.needs_fallback(&[text.clone(), part(2, "chart")]));
    assert!(formats.needs_fallback(&[text.clone(), part(1, "other")]));
    assert!(formats.needs_fallback(&[Part::data("presentation", json!({}))]));
    assert!(formats.needs_fallback(&[part(1, "chart")]));
    let metadata = Part::data("mcp_structured", json!({"format":"chart"}));
    let mut ambiguous = vec![
        text.clone(),
        part(1, "chart"),
        metadata.clone(),
        part(1, "json-render"),
    ];
    formats.project_parts(&mut ambiguous);
    assert_eq!(ambiguous, vec![text, metadata]);
    assert_eq!(formats.header_value().as_deref(), Some("chart,json-render"));
    assert_eq!(PresentationFormats::default().header_value(), None);
    assert!("a,".repeat(513).parse::<PresentationFormats>().is_err());
    for raw in [
        "*",
        "Chart",
        "a,,b",
        "chart\nwrong",
        "1/chart",
        &"a".repeat(65),
    ] {
        assert!(raw.parse::<PresentationFormats>().is_err());
    }
    Ok(())
}

#[test]
fn document_bounds_include_utf8_and_asset_metadata() -> TestResult {
    let mut doc = document();
    doc.assets = (0..MAX_PRESENTATION_ASSETS)
        .map(|i| BlobId::new(format!("sha256:{i:064x}")))
        .collect::<Result<_, _>>()?;
    let spare = MAX_PRESENTATION_BYTES - doc.to_blob()?.bytes.len();
    doc.content["title"] = Value::String(format!("费用{}", "x".repeat(spare)));
    let blob = doc.to_blob()?;
    assert_eq!(blob.bytes.len(), MAX_PRESENTATION_BYTES);
    assert_eq!(blob.mime, PRESENTATION_MIME);
    assert_eq!(PresentationDocument::from_blob(&blob)?, doc);
    doc.content["title"] = Value::String(format!("费用{}", "x".repeat(spare + 1)));
    assert!(doc.to_blob().is_err());
    doc.content["title"] = json!("short");
    doc.assets
        .push(BlobId::new(format!("sha256:{}", "b".repeat(64)))?);
    assert!(doc.to_blob().is_err());
    doc.assets.truncate(1);
    doc.assets.push(doc.assets[0].clone());
    assert!(doc.to_blob().is_err());
    Ok(())
}

#[test]
fn encoding_and_reading_reject_the_same_unsafe_envelopes() -> TestResult {
    let mut doc = document();
    let mut nested = json!(1);
    for _ in 0..MAX_PRESENTATION_DEPTH {
        nested = Value::Array(vec![nested]);
    }
    doc.content["title"] = nested.clone();
    assert_eq!(PresentationDocument::from_blob(&doc.to_blob()?)?, doc);
    doc.content["title"] = json!({"deeper": nested});
    assert!(doc.to_blob().is_err());
    let forged = BlobData::new(PRESENTATION_MIME, None, serde_json::to_vec(&doc)?);
    assert!(PresentationDocument::from_blob(&forged).is_err());

    for invalid in [
        json!({"version": 2}),
        json!({"format": ""}),
        json!({"content": {}}),
        json!({"content": []}),
        json!({"assets": ["sha256:wrong"]}),
        json!({"assets": [format!("sha256:{}", "C".repeat(64))]}),
        json!({"unknown": {}}),
    ] {
        let mut raw = serde_json::to_value(document())?;
        raw.as_object_mut()
            .ok_or("not an object")?
            .extend(invalid.as_object().ok_or("not an object")?.clone());
        let blob = BlobData::new(PRESENTATION_MIME, None, serde_json::to_vec(&raw)?);
        assert!(PresentationDocument::from_blob(&blob).is_err());
    }
    let mut ordinary = document().to_blob()?;
    ordinary.mime = "application/json".into();
    assert!(PresentationDocument::from_blob(&ordinary).is_err());
    Ok(())
}

#[test]
fn presentation_formats_ergonomics_and_split_asset_errors() -> TestResult {
    let empty = PresentationFormats::try_from_formats(std::iter::empty::<&str>())?;
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
    assert!(!empty.contains("chart"));
    assert_eq!(empty.iter().collect::<Vec<_>>(), Vec::<&str>::new());
    assert_eq!(empty.header_value(), None);

    let max_len_format = "a".repeat(MAX_PRESENTATION_FORMAT_LEN);
    let formats = PresentationFormats::try_from_formats([
        " json-render ",
        "chart",
        "json-render",
        max_len_format.as_str(),
    ])?;
    assert!(!formats.is_empty());
    assert_eq!(formats.len(), 3);
    assert!(formats.contains("chart"));
    assert!(formats.contains("json-render"));
    assert!(formats.contains(&max_len_format));
    assert!(!formats.contains("unknown"));
    assert_eq!(
        formats.iter().collect::<Vec<_>>(),
        vec![max_len_format.as_str(), "chart", "json-render"]
    );
    assert_eq!(
        formats.header_value().as_deref(),
        Some(format!("{max_len_format},chart,json-render").as_str())
    );

    let too_long_format = "a".repeat(MAX_PRESENTATION_FORMAT_LEN + 1);
    assert!(PresentationFormats::try_from_formats([too_long_format]).is_err());
    assert!(PresentationFormats::try_from_formats([""]).is_err());

    // Build a set of valid distinct formats whose comma-joined header exceeds 1024 bytes.
    let overflow: Vec<String> = (0..20)
        .map(|i| format!("fmt-{i:02}-{}", "x".repeat(50)))
        .collect();
    assert!(
        overflow.iter().map(String::len).sum::<usize>() + overflow.len() - 1
            > MAX_PRESENTATION_FORMATS_HEADER_BYTES
    );
    assert!(PresentationFormats::try_from_formats(overflow).is_err());

    // Split diagnostics: invalid asset ID vs duplicate asset ID must produce distinct errors.
    let mut invalid_asset_doc = document();
    invalid_asset_doc.assets = vec![BlobId::new("sha256:not-a-digest")?];
    let Err(invalid_err) = invalid_asset_doc.to_blob() else {
        return Err("invalid asset digest must fail".into());
    };

    let valid_asset = BlobId::new(format!("sha256:{}", "e".repeat(64)))?;
    let mut duplicate_asset_doc = document();
    duplicate_asset_doc.assets = vec![valid_asset.clone(), valid_asset];
    let Err(duplicate_err) = duplicate_asset_doc.to_blob() else {
        return Err("duplicate asset ID must fail".into());
    };

    assert_ne!(invalid_err, duplicate_err);
    assert!(invalid_err.contains("sha256"));
    assert!(duplicate_err.contains("duplicate"));
    Ok(())
}
