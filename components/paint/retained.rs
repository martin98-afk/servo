/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 仅保留本画布的 WebRender 命令。资源键和命中测试表不能跨文档迁移。
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use webrender_api::units::{LayoutRect, LayoutSize, LayoutTransform};
use webrender_api::{BuiltDisplayList, PipelineId, PropertyBindingKey};

/// 每次几何提交持有独立信号，旧事务完成不能误放行新布局。
#[derive(Clone, Default)]
pub(crate) struct GeometryFence(Arc<AtomicBool>);

impl GeometryFence {
    pub fn request(&self) -> webrender_api::NotificationRequest {
        webrender_api::NotificationRequest::new(
            webrender_api::Checkpoint::FrameBuilt,
            Box::new(self.clone()),
        )
    }

    pub fn published(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

impl webrender_api::NotificationHandler for GeometryFence {
    fn notify(&self, when: webrender_api::Checkpoint) {
        if matches!(when, webrender_api::Checkpoint::FrameBuilt) {
            self.0.store(true, Ordering::Release);
        }
    }
}

#[derive(PartialEq)]
pub(crate) struct Layer {
    pub pipeline: PipelineId,
    pub region: LayoutRect,
    pub scale: f32,
    pub extent: u32,
    pub binding: PropertyBindingKey<LayoutTransform>,
    pub transform: LayoutTransform,
}

type Composition = (LayoutSize, Vec<Layer>);

#[derive(Default)]
struct Page {
    len: usize,
    nodes: (usize, usize),
    data: Option<webrender_api::DisplayListPayload>,
}

#[derive(Default)]
pub(crate) struct Retained {
    // 首项对应已提交的根场景。根列表只含裁剪、变换和 iframe 引用。
    roots: Vec<(Composition, BuiltDisplayList)>,
    pub stats: [u64; 5],
    pub geometry: Option<GeometryFence>,
    // 仅在连续两帧长度相同时开始留副本，跳过不断增长的流式页。
    pages: rustc_hash::FxHashMap<PipelineId, Page>,
    bytes: usize,
}

impl Retained {
    pub fn compose(
        &mut self,
        size: LayoutSize,
        layers: Vec<Layer>,
        build: impl FnOnce(&[Layer]) -> BuiltDisplayList,
    ) -> Option<BuiltDisplayList> {
        let key = (size, layers);
        if let Some(index) = self.roots.iter().position(|(old, _)| old == &key) {
            if index == 0 {
                self.stats[0] += 1;
                return None;
            }
            self.roots[..=index].rotate_right(1);
            self.stats[1] += 1;
            return Some(self.roots[0].1.clone());
        }
        let list = build(&key.1);
        self.stats[2] += 1;
        if key.1.len() <= 16 {
            self.roots.truncate(3);
            self.roots.insert(0, (key, list.clone()));
        } else {
            self.roots.clear();
        }
        Some(list)
    }

    pub fn forget(&mut self, id: PipelineId) {
        if let Some(page) = self.pages.remove(&id) &&
            page.data.is_some()
        {
            self.bytes -= page.len;
        }
    }

    pub fn unchanged(
        &mut self,
        id: PipelineId,
        data: &webrender_api::DisplayListPayload,
        nodes: (usize, usize),
    ) -> bool {
        let len = data.items_data.len() + data.spatial_tree.len();
        self.stats[4] += 1;
        if len > 128 * 1024 {
            self.forget(id);
            return false;
        }
        let page = self.pages.entry(id).or_default();
        let same_shape = page.len == len && page.nodes == nodes;
        if let Some(old) = &page.data {
            // 检查节点计数、空间树和完整绘制指令，时间戳不参与相等判定。
            if same_shape &&
                old.spatial_tree == data.spatial_tree &&
                old.items_data == data.items_data
            {
                self.stats[3] += 1;
                return true;
            }
            self.bytes -= page.len;
            page.data = None;
        } else if same_shape && self.bytes + len <= 512 * 1024 {
            // 相同长度的动画也可能每帧变动，比较失败后至少跳过一次复制。
            self.bytes += len;
            page.data = Some(data.clone());
        }
        page.len = len;
        page.nodes = nodes;
        false
    }

    pub fn park(&mut self) {
        self.pages.clear();
        self.bytes = 0;
    }

    pub fn reset(&mut self) {
        self.park();
        self.roots.clear();
        self.geometry = None;
    }
}

#[cfg(test)]
mod tests {
    use webrender_api::DisplayListPayload;

    use super::*;

    #[test]
    fn only_a_published_generation_releases_its_reader() {
        let first = GeometryFence::default();
        let other = GeometryFence::default();
        let old = first.request();
        drop(other.request());
        old.notify();
        assert!(first.published());
        assert!(!other.published());
    }

    #[test]
    fn retained_content_requires_identical_nodes_space_and_commands() {
        let id = PipelineId(3, 5);
        let mut data = DisplayListPayload {
            items_data: vec![0; 32],
            spatial_tree: vec![0; 16],
        };
        let mut cache = Retained::default();
        for change in 0..3 {
            assert!(!cache.unchanged(id, &data, (2, 1)));
            assert!(!cache.unchanged(id, &data, (2, 1)));
            assert!(cache.unchanged(id, &data, (2, 1)));
            match change {
                0 => data.items_data[3] = 4,
                1 => data.spatial_tree[2] = 5,
                _ => assert!(!cache.unchanged(id, &data, (3, 1))),
            }
            if change < 2 {
                assert!(!cache.unchanged(id, &data, (2, 1)));
            }
            cache.forget(id);
            assert_eq!(cache.bytes, 0);
        }
    }

    #[test]
    fn parked_pages_release_copies_and_keep_root_replay() {
        let mut cache = Retained::default();
        for x in [20., 30., 20., 20.] {
            cache.compose(LayoutSize::new(x, 100.), vec![], |_| {
                BuiltDisplayList::default()
            });
        }
        assert_eq!(cache.stats[..3], [1, 1, 2]);
        let data = DisplayListPayload {
            items_data: vec![1; 128 * 1024],
            spatial_tree: vec![],
        };
        for i in 0..8 {
            for _ in 0..2 {
                cache.unchanged(PipelineId(3, i), &data, (1, 1));
            }
        }
        assert_eq!(cache.bytes, 512 * 1024);
        cache.park();
        assert_eq!(cache.bytes, 0);
        assert!(
            cache
                .compose(LayoutSize::new(30., 100.), vec![], |_| {
                    BuiltDisplayList::default()
                })
                .is_some()
        );
        assert_eq!(cache.stats[1], 2);
    }
}
