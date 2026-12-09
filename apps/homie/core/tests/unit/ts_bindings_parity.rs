// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::fs;
use std::path::PathBuf;

use o_machine_homie_core::contract::render_typescript_bindings;

use crate::TestResult;

fn generated_bindings_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("web")
        .join("src")
        .join("bridge")
        .join("generated")
}

#[test]
fn ts_bindings_match_rust_contracts() -> TestResult {
    let expected = render_typescript_bindings();
    let target_dir = generated_bindings_dir();

    if std::env::var("OMACHINE_HOMIE_UPDATE_BINDINGS").as_deref() == Ok("1") {
        fs::create_dir_all(&target_dir)?;
        for (filename, content) in &expected {
            fs::write(target_dir.join(filename), content)?;
        }
    }

    for (filename, expected_content) in &expected {
        let path = target_dir.join(filename);
        let actual_content = fs::read_to_string(&path).map_err(|err| {
            format!(
                "missing generated TypeScript binding '{}' ({err}); regenerate with OMACHINE_HOMIE_UPDATE_BINDINGS=1",
                path.display()
            )
        })?;
        assert_eq!(
            actual_content,
            *expected_content,
            "TypeScript contract drift detected in '{}'; regenerate with OMACHINE_HOMIE_UPDATE_BINDINGS=1",
            path.display()
        );
    }

    Ok(())
}
