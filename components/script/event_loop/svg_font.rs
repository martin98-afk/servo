/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use std::sync::{Arc, Mutex};

use app_units::Au;
use fonts::{
    FallbackFontSelectionOptions, FontContext, FontDataAndIndex, FontDescriptor,
    FontFamilyDescriptor, FontSearchScope, fallback_font_families,
};
use icu_locale_core::subtags::Language;
use net_traits::image_cache::FontResolver;
use resvg::usvg::{Font, FontData, FontFamily, FontKey, FontStretch, FontStyle, fontdb};
use rustc_hash::FxHashMap;
use style::computed_values::font_optical_sizing::T as FontOpticalSizing;
use style::properties::longhands::font_variant_caps::computed_value::T as FontVariantCaps;
use style::values::computed::font::{
    FamilyName, FontFamilyNameSyntax, GenericFontFamily, SingleFontFamily,
};
use style::values::computed::{
    FontStyle as ServoFontStyle, FontSynthesis, FontSynthesisStyle, FontWeight,
    FontWidth as ServoFontWidth,
};
use webrender_api::FontVariation;

/// Used to dynamically query fonts used in SVGs and insert them into the fontDB used when rasterizing.
#[derive(MallocSizeOf)]
pub struct SvgFontResolver {
    #[conditional_malloc_size_of]
    context: Arc<FontContext>,
    /// A small cache mapping [`resvg::usvg::Font`] to [`resvg::usvg::FontKey`]
    font_cache: Mutex<FxHashMap<Font, FontKey>>,
    /// Fallback fonts ordered by insertion; filtering by `used` preserves the family priority order.
    fallback_cache: Mutex<FxHashMap<(char, u16, bool), Vec<FontKey>>>,
    /// 只追加不删除，保证不同 SVG 和动画帧中的 FontKey 始终指向同一字形面。
    database: Mutex<Vec<fontdb::FaceInfo>>,
}

impl SvgFontResolver {
    pub(crate) fn new(context: Arc<FontContext>) -> Self {
        Self {
            context,
            database: Mutex::new(Vec::new()),
            font_cache: Mutex::new(FxHashMap::default()),
            fallback_cache: Mutex::new(FxHashMap::default()),
        }
    }

    fn insert_font_data(&self, font: &FontDataAndIndex) -> Option<FontKey> {
        let mut faces = self.database.lock().unwrap();
        let matches = |face: &fontdb::FaceInfo| {
            face.index == font.index &&
                matches!(&face.source, fontdb::Source::Binary(data)
                    if std::ptr::eq((**data).as_ref(), font.data.as_ref()))
        };
        if let Some(pos) = faces.iter().position(matches) {
            return Some(FontKey(pos as u64));
        }

        // 字体集合中可能有无法解析的成员，按实际索引匹配，不能按返回顺序取值。
        let mut db = fontdb::Database::new();
        db.load_font_source(fontdb::Source::Binary(Arc::new(font.data.clone())));
        let pos = db.faces().position(matches)?;
        let key = FontKey((faces.len() + pos) as u64);
        faces.extend(db.faces().cloned());
        Some(key)
    }

    fn fallback_style(&self, key: FontKey) -> Option<(u16, bool)> {
        let faces = self.database.lock().unwrap();
        let face = faces.get(key.0 as usize)?;
        #[cfg(target_os = "macos")]
        let sans = face.monospaced ||
            face.families.iter().any(|(name, _)| {
                matches!(name.as_str(), "Helvetica" | "Helvetica Neue" | "Arial") ||
                    name.contains("Sans")
            });
        #[cfg(not(target_os = "macos"))]
        let sans = false;
        Some((face.weight.0, sans))
    }
}

fn font_to_fontdescriptor(font: &Font) -> FontDescriptor {
    let style = match font.style() {
        FontStyle::Normal => ServoFontStyle::normal(),
        FontStyle::Italic => ServoFontStyle::ITALIC,
        FontStyle::Oblique => ServoFontStyle::OBLIQUE,
    };

    let width = match font.stretch() {
        FontStretch::UltraCondensed => ServoFontWidth::ULTRA_CONDENSED,
        FontStretch::ExtraCondensed => ServoFontWidth::EXTRA_CONDENSED,
        FontStretch::Condensed => ServoFontWidth::CONDENSED,
        FontStretch::SemiCondensed => ServoFontWidth::SEMI_CONDENSED,
        FontStretch::Normal => ServoFontWidth::NORMAL,
        FontStretch::SemiExpanded => ServoFontWidth::SEMI_EXPANDED,
        FontStretch::Expanded => ServoFontWidth::EXPANDED,
        FontStretch::ExtraExpanded => ServoFontWidth::EXTRA_EXPANDED,
        FontStretch::UltraExpanded => ServoFontWidth::ULTRA_EXPANDED,
    };

    let variation_settings = font
        .variations()
        .iter()
        .map(|variation| FontVariation {
            tag: u32::from_be_bytes(variation.tag),
            value: variation.value,
        })
        .collect();

    FontDescriptor {
        weight: FontWeight::from_float(font.weight() as f32),
        width,
        style,
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings,
        synthesis_weight: FontSynthesis::Auto,
        synthesis_style: FontSynthesisStyle::Auto,
        synthesis_small_caps: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
    }
}

fn fallback_descriptor(weight: u16) -> FontDescriptor {
    FontDescriptor {
        weight: FontWeight::from_float(f32::from(weight)),
        width: ServoFontWidth::hundred(),
        style: ServoFontStyle::normal(),
        variant: FontVariantCaps::Normal,
        pt_size: Au::from_px(16),
        variation_settings: vec![],
        synthesis_weight: FontSynthesis::Auto,
        synthesis_style: FontSynthesisStyle::Auto,
        synthesis_small_caps: FontSynthesis::Auto,
        optical_sizing: FontOpticalSizing::Auto,
    }
}

fn fontfamily_to_singlefontfamily(family: &FontFamily) -> SingleFontFamily {
    match family {
        FontFamily::Serif => SingleFontFamily::Generic(GenericFontFamily::Serif),
        FontFamily::SansSerif => SingleFontFamily::Generic(GenericFontFamily::SansSerif),
        FontFamily::Cursive => SingleFontFamily::Generic(GenericFontFamily::Cursive),
        FontFamily::Fantasy => SingleFontFamily::Generic(GenericFontFamily::Fantasy),
        FontFamily::Monospace => SingleFontFamily::Generic(GenericFontFamily::Monospace),
        FontFamily::Named(name) => SingleFontFamily::FamilyName(FamilyName {
            name: name.as_str().into(),
            syntax: FontFamilyNameSyntax::Quoted,
        }),
    }
}

impl resvg::usvg::FontResolver for SvgFontResolver {
    fn select_font(&self, font: &Font) -> Option<FontKey> {
        if let Some(font_key) = self.font_cache.lock().unwrap().get(font) {
            return Some(*font_key);
        }

        let font_descriptor = font_to_fontdescriptor(font);

        // 作者指定的字体都不可用时，仍需要一个起始字体才能继续逐字回退。
        for family in font.families().iter().chain([&FontFamily::SansSerif]) {
            let family_descriptor = FontFamilyDescriptor::new(
                fontfamily_to_singlefontfamily(family),
                FontSearchScope::Any,
            );

            let Some(font_template) = self
                .context
                .matching_templates(&font_descriptor, &family_descriptor)
                .into_iter()
                .next()
            else {
                log::debug!(
                    "Cannot find matching font_template from font {font:?}, font-descriptor {font_descriptor:?}, family_descriptor: {family_descriptor:?} for this family {family:?}"
                );
                continue;
            };

            let Some(font_ref) = self.context.font(font_template, &font_descriptor) else {
                continue;
            };

            let Ok(data_and_index) = font_ref.font_data_and_index() else {
                continue;
            };

            let Some(font_key) = self.insert_font_data(data_and_index) else {
                continue;
            };
            self.font_cache
                .lock()
                .unwrap()
                .insert(font.clone(), font_key);
            return Some(font_key);
        }

        None
    }

    fn select_fallback(&self, character: char, font: &Font, used: &[FontKey]) -> Option<FontKey> {
        // 与升级前一致，按实际选中的首个字体回退，避免候选列表中的其他字体影响中文字形。
        let (weight, sans) = used
            .first()
            .and_then(|key| self.fallback_style(*key))
            .unwrap_or((font.weight(), false));
        let cache_key = (character, weight, sans);
        if let Some(keys) = self.fallback_cache.lock().unwrap().get(&cache_key) {
            for key in keys {
                if !used.contains(key) {
                    return Some(*key);
                }
            }
        }

        let fallback_options =
            FallbackFontSelectionOptions::new(character, None, Language::UNKNOWN)
                .with_sans_serif(sans);
        let families = fallback_font_families(fallback_options);
        let fallback_descriptor = fallback_descriptor(weight);

        for family in families {
            let family = FontFamilyDescriptor::new(
                SingleFontFamily::FamilyName(FamilyName {
                    name: family.into(),
                    syntax: FontFamilyNameSyntax::Quoted,
                }),
                FontSearchScope::Any,
            );

            let font_templates = self
                .context
                .matching_templates(&fallback_descriptor, &family);

            for font_template in font_templates {
                let Some(font_ref) = self.context.font(font_template, &fallback_descriptor) else {
                    continue;
                };
                if !font_ref.has_glyph_for(character) {
                    continue;
                }

                let Ok(data_and_index) = font_ref.font_data_and_index() else {
                    continue;
                };

                let Some(key) = self.insert_font_data(data_and_index) else {
                    continue;
                };
                if used.contains(&key) {
                    continue;
                }

                let mut cache = self.fallback_cache.lock().unwrap();
                let keys = cache.entry(cache_key).or_default();
                if !keys.contains(&key) {
                    keys.push(key);
                }
                return Some(key);
            }
        }
        None
    }

    fn load(&self, key: FontKey) -> Option<FontData> {
        let faces = self.database.lock().unwrap();
        let face = faces.get(key.0 as usize)?;
        let fontdb::Source::Binary(data) = &face.source else {
            return None;
        };
        Some(FontData {
            data: data.clone(),
            index: face.index,
        })
    }
}

impl FontResolver for SvgFontResolver {}
