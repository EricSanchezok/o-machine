// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Pure unit tests for `kernel::skill` deterministic tree hashing.

use crate::TestResult;

#[test]
fn skill_tree_sha256_is_order_independent_for_requirements() -> TestResult {
    let req_a = vec![
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("alpha@1.0")?,
            operations: vec!["b".to_owned(), "a".to_owned()],
        },
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("beta@2.0")?,
            operations: vec!["y".to_owned(), "x".to_owned()],
        },
    ];
    let req_b = vec![
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("beta@2.0")?,
            operations: vec!["x".to_owned(), "y".to_owned()],
        },
        proto::InterfaceRequirement {
            interface: proto::InterfaceContract::parse("alpha@1.0")?,
            operations: vec!["a".to_owned(), "b".to_owned()],
        },
    ];
    let hash_a = kernel::skill::compute_skill_tree_sha256("s", "d", &req_a, &[]);
    let hash_b = kernel::skill::compute_skill_tree_sha256("s", "d", &req_b, &[]);
    assert_eq!(hash_a, hash_b);
    Ok(())
}
