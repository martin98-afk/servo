/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use paint_api::{PaintMessage, PaintProxy};
use servo_base::id::PainterId;
use webrender_api::{DocumentId, FramePublishId, FrameReadyParams};

#[derive(Clone)]
pub(crate) struct RenderNotifier {
    painter_id: PainterId,
    paint_proxy: PaintProxy,
}

impl RenderNotifier {
    pub(crate) fn new(painter_id: PainterId, paint_proxy: PaintProxy) -> RenderNotifier {
        RenderNotifier {
            painter_id,
            paint_proxy,
        }
    }
}

impl webrender_api::RenderNotifier for RenderNotifier {
    fn clone(&self) -> Box<dyn webrender_api::RenderNotifier> {
        Box::new(RenderNotifier::new(
            self.painter_id,
            self.paint_proxy.clone(),
        ))
    }

    fn wake_up(&self, composite_needed: bool) {
        // 回收纹理时后端只发送资源更新。不能伪造一帧，否则会提前扣减在途帧计数。
        if !composite_needed {
            self.paint_proxy
                .send(PaintMessage::WebRenderResourcesReady(self.painter_id));
        }
    }

    fn new_frame_ready(
        &self,
        document_id: DocumentId,
        _: FramePublishId,
        frame_ready_params: &FrameReadyParams,
    ) {
        self.paint_proxy.send(PaintMessage::NewWebRenderFrameReady(
            self.painter_id,
            document_id,
            frame_ready_params.render,
        ));
    }
}
