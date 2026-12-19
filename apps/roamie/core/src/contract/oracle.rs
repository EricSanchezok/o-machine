// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Model choices exclude provider configuration, credentials and probe diagnostics.

use proto::control::ModelSnapshot;
use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoices {
    pub model_ids: Vec<String>,
    pub route_aliases: Vec<String>,
}

impl From<&ModelSnapshot> for ModelChoices {
    fn from(snapshot: &ModelSnapshot) -> Self {
        Self {
            model_ids: snapshot
                .models
                .iter()
                .map(|model| model.id.clone())
                .collect(),
            route_aliases: snapshot.route_aliases.clone(),
        }
    }
}
