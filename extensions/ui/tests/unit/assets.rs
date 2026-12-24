// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use super::TestResult;
use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, Rgba, RgbaImage};
use om_ext_ui::{
    client::PreparedAnswer,
    contract::{Answer, Resource, ResourceKind},
};
use proto::BlobId;
use serde_json::json;
use std::io::Cursor;

fn image(name: &str) -> Resource {
    Resource {
        name: name.to_owned(),
        kind: ResourceKind::Image,
    }
}

#[test]
fn only_direct_distinct_aliases_can_share_a_manifest_entry() -> TestResult {
    let layout = r#"<Image label="A" source="photo"/><Image label="B" source="copy"/>"#;
    let compiled = Answer::compile(layout, vec![image("photo"), image("copy")])?;
    let id = BlobId::from_content(b"sample");
    let document = compiled.document(vec![id.clone(), id])?;
    assert_eq!(document.format, "om-ui-v3");
    assert_eq!(document.assets.len(), 1);
    Answer::from_document(&document)?;
    let mut legacy = document.clone();
    legacy.format = "om-ui-v2".into();
    assert!(Answer::from_document(&legacy).is_err());
    for aliases in [
        json!({"copy":"absent"}),
        json!({"copy":"copy"}),
        json!({"photo":"photo","copy":"photo"}),
        json!({"copy":"photo","chained":"copy"}),
        json!({"copy":"photo","":"photo"}),
    ] {
        let mut invalid = document.clone();
        invalid.content.insert("aliases".into(), aliases);
        assert!(Answer::from_document(&invalid).is_err());
    }
    Ok(())
}

#[test]
fn high_entropy_photos_share_the_wire_budget_without_losing_transparency() -> TestResult {
    let layout = r#"<Image label="A" source="photo"/><Image label="B" source="cutout"/>"#;
    let compiled = Answer::compile(layout, vec![image("photo"), image("cutout")])?;
    let mut seed = 345_u32;
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed.to_be_bytes()[0]
    };
    let mut assets = Vec::new();
    for transparent in [true, false] {
        let image = RgbaImage::from_fn(640, 640, |_, _| {
            Rgba([
                next(),
                next(),
                next(),
                if transparent { next() } else { 255 },
            ])
        });
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, ImageFormat::Png)?;
        assets.push(bytes.into_inner());
    }
    assets.reverse();
    let doc = compiled.document(
        assets
            .iter()
            .map(|bytes| BlobId::from_content(bytes))
            .collect(),
    )?;
    let prepared = PreparedAnswer::from_bytes(&doc, assets)?;
    let (view, _) = prepared.interact(None, None)?;
    assert!(view.images.values().map(String::len).sum::<usize>() <= 2 * 1024 * 1024);
    assert!(view.images["photo"].starts_with("data:image/jpeg;base64,"));
    let uri = view.images["cutout"]
        .strip_prefix("data:image/png;base64,")
        .ok_or("missing alpha preview")?;
    let cutout = image::load_from_memory(&STANDARD.decode(uri)?)?.into_rgba8();
    assert!(cutout.width() < 640);
    assert!(cutout.pixels().any(|p| p[3] < 255));
    Ok(())
}
