// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! External Body Adapter subsystem (`BodyRegistry` + `om-body/0-beta` transports & `OMBF` codec).

pub(crate) mod registry;
mod rpc;
mod skills_sync;
pub(crate) mod transport;

pub(crate) use registry::{BodyRegistry, InstallConnectionResult};
pub(crate) use rpc::ToolProgressSender;
pub use transport::frame::{
    DecodedMediaFrame, MediaFrameCodec, MediaFrameHeader, MediaKindByte, OMBF_MAGIC, OMBF_VERSION,
};
pub(crate) use transport::{BodyConnectionHandle, BodyTransportEvent};
