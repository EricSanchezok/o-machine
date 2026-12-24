// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Behavioral coverage of the production compiler and client interpreter.
mod calculations;
mod documents;

use om_ext_ui::{
    client::PreparedAnswer,
    contract::{Answer, Resource, ResourceKind},
};
use proto::BlobId;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn program(layout: &str, body: &str) -> Result<PreparedAnswer, Box<dyn std::error::Error>> {
    let resource = Resource {
        name: "program".into(),
        kind: ResourceKind::Program,
    };
    let answer = Answer::compile(layout, vec![resource])?;
    let bytes = body.as_bytes().to_owned();
    let document = answer.document(vec![BlobId::from_content(&bytes)])?;
    Ok(PreparedAnswer::from_bytes(&document, vec![bytes])?)
}
