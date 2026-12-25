// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Optional native location adapter. No positions, prompts or settings cross the JS bridge.
use super::{RoamieRuntimeHandle, execute};
use crate::{BridgeError, callbacks::LocationSensor, types::MobilePlatform};
use o_machine_roamie_core::runtime;

struct Sensor(Box<dyn LocationSensor>);

impl runtime::LocationSensor for Sensor {
    async fn wait_interactive(&self) -> bool {
        self.0.wait_interactive().await
    }

    async fn observe(&self, purpose: runtime::LocationPurpose) -> Option<runtime::LocationReading> {
        self.0.observe(purpose.into()).await.map(Into::into)
    }
}

#[uniffi::export]
impl RoamieRuntimeHandle {
    pub async fn serve_location(
        &self,
        platform: MobilePlatform,
        sensor: Box<dyn LocationSensor>,
    ) -> Result<(), BridgeError> {
        let runtime = self.runtime.clone();
        execute(async move {
            runtime
                .serve_location(platform.into(), Sensor(sensor))
                .await
        })
        .await
    }
}
