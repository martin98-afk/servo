/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! 同一引擎下只共享不可变字节，不共享字体实例、图像键或显存对象。
use std::cell::{Cell, RefCell};
use std::hash::BuildHasher;
use std::sync::{Arc, Weak};

// 两路组相联。每类最多 256 个弱引用，索引饱和后每次仍只探查一组。
type Entry = (u64, Weak<Vec<u8>>);
const SETS: usize = 128;

#[derive(Default)]
pub(crate) struct Resources {
    fonts: Index,
    images: Index,
    hits: Cell<u64>,
    reused: Cell<u64>,
}

type Index = RefCell<Vec<[Entry; 2]>>;

impl Resources {
    pub fn stats(&self) -> [u64; 2] {
        [self.hits.get(), self.reused.get()]
    }

    pub fn font(&self, bytes: Arc<Vec<u8>>) -> Arc<Vec<u8>> {
        self.share(&self.fonts, bytes)
    }

    pub fn image(&self, bytes: Arc<Vec<u8>>) -> Arc<Vec<u8>> {
        self.share(&self.images, bytes)
    }

    fn share(&self, index: &Index, bytes: Arc<Vec<u8>>) -> Arc<Vec<u8>> {
        let n = bytes.len();
        if !(4096..=8 * 1024 * 1024).contains(&n) {
            return bytes;
        }
        // 固定开销的三段采样只用于寻找候选，命中必须验证每个字节。
        let key = rustc_hash::FxBuildHasher.hash_one((
            n,
            &bytes[..64],
            &bytes[n / 2..n / 2 + 64],
            &bytes[n - 64..],
        ));
        let mut table = index.borrow_mut();
        if table.is_empty() {
            table.resize_with(SETS, Default::default);
        }
        let pair = &mut table[key as usize % SETS];
        for i in 0..2 {
            if pair[i].0 != key {
                continue;
            }
            let Some(other) = pair[i].1.upgrade() else {
                continue;
            };
            if Arc::ptr_eq(&other, &bytes) {
                return bytes;
            }
            if other == bytes {
                pair.swap(0, i);
                self.hits.set(self.hits.get() + 1);
                self.reused.set(self.reused.get() + n as u64);
                return other;
            }
        }
        // 优先覆盖已释放的槽，其次替换最近未命中的一项。
        if pair[0].1.strong_count() != 0 {
            pair.swap(0, 1);
        }
        pair[0] = (key, Arc::downgrade(&bytes));
        bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_matches_only_without_pinning_or_crossing_resource_kinds() {
        let pool = Resources::default();
        let data = || Arc::new(vec![3; 4096]);
        let a = pool.image(data());
        assert!(Arc::ptr_eq(&a, &pool.image(data())));
        assert!(!Arc::ptr_eq(&a, &pool.font(data())));
        let mut b = data();
        Arc::make_mut(&mut b)[70] = 4;
        let b = pool.image(b);
        assert_eq!(b[70], 4);
        assert!(Arc::ptr_eq(&a, &pool.image(data())));
        assert!(Arc::ptr_eq(&b, &pool.image(Arc::new((*b).clone()))));
        assert_eq!(pool.stats(), [3, 3 * 4096]);
        let live: Vec<_> = (0u32..512)
            .map(|id| {
                let mut item = vec![3; 4096];
                item[..4].copy_from_slice(&id.to_le_bytes());
                pool.image(Arc::new(item))
            })
            .collect();
        assert_eq!(pool.images.borrow().len(), SETS);
        assert!(Arc::ptr_eq(
            &live[511],
            &pool.image(Arc::new((*live[511]).clone()))
        ));
        let weak = Arc::downgrade(&a);
        drop(a);
        assert!(weak.upgrade().is_none());
    }
}
