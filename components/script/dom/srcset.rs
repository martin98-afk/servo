/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use cssparser::Parser;
use js::context::NoGC;
use script_bindings::dom::UnrootedDom;
use script_bindings::domstring::is_valid_floating_point_number_string;
use script_bindings::inheritance::Castable;
use script_bindings::str::USVString;
use style::attr::parse_unsigned_integer;
use style::stylesheets::CssRuleType;
use style::values::specified::source_size_list::SourceSizeList;
use style_traits::ParsingMode;
use xml5ever::local_name;

use crate::css::css::{ANONYMOUS_CONTENT_URL_DATA, parser_context_for_anonymous_content};
use crate::dom::htmlimageelement::HTMLImageElement;
use crate::dom::htmlpictureelement::HTMLPictureElement;
use crate::dom::htmlsourceelement::HTMLSourceElement;
use crate::dom::medialist::MediaList;
use crate::dom::node::NodeTraits;
use crate::dom::{Document, Element, Node};

/// Supported image MIME types as defined by
/// <https://mimesniff.spec.whatwg.org/#image-mime-type>.
///
/// Keep this in sync with 'detect_image_format' from components/pixels/lib.rs.
const SUPPORTED_IMAGE_MIME_TYPES: &[&str] = &[
    "image/bmp",
    "image/gif",
    "image/jpeg",
    "image/jpg",
    "image/pjpeg",
    "image/png",
    "image/apng",
    "image/x-png",
    "image/svg+xml",
    "image/vnd.microsoft.icon",
    "image/x-icon",
    "image/webp",
];

/// <https://html.spec.whatwg.org/multipage/#image-source>
#[derive(Debug, PartialEq)]
pub struct ImageSource<'a> {
    pub url: &'a str,
    pub descriptor: Descriptor,
}

/// <https://html.spec.whatwg.org/multipage/#width-descriptor>
/// <https://html.spec.whatwg.org/multipage/#pixel-density-descriptor>
#[derive(Debug, Default, PartialEq)]
pub struct Descriptor {
    pub width: Option<u32>,
    pub density: Option<f64>,
}

/// <https://html.spec.whatwg.org/multipage/#update-the-source-set>
/// Only the dimension attribute source needs to survive a synchronous update.
/// Stop at the first valid candidate of the first matching preceding source.
pub(crate) fn update_dimension_attribute_source<'a>(
    no_gc: &'a NoGC,
    image: &HTMLImageElement,
) -> Option<UnrootedDom<'a, Element>> {
    let element = image.upcast::<Element>();
    let source = image
        .upcast::<Node>()
        .get_parent_node_unrooted(no_gc)
        .filter(|parent| parent.is::<HTMLPictureElement>())
        .and_then(|picture| {
            picture
                .children_unrooted(no_gc)
                .filter_map(UnrootedDom::downcast::<Element>)
                .take_while(|child| child != element)
                .find(|child| {
                    if !child.is::<HTMLSourceElement>() {
                        return false;
                    }
                    let Some(srcset) = child.get_attribute_string_ref(&local_name!("srcset"))
                    else {
                        return false;
                    };
                    // Check type and media before tokenizing potentially large candidate lists.
                    if let Some(type_) = child.get_attribute_string_ref(&local_name!("type"))
                        && !is_supported_image_mime_type(&type_.value())
                    {
                        return false;
                    }
                    if let Some(media) = child.get_attribute_string_ref(&local_name!("media"))
                        && !MediaList::matches_environment(&child.owner_document(), &media.value())
                    {
                        return false;
                    }
                    parse_a_srcset_attribute(&srcset.value()).next().is_some()
                })
        });

    let dimensions = source.as_ref().filter(|source| {
        source.has_attribute(&local_name!("width")) || source.has_attribute(&local_name!("height"))
    });
    image.set_dimension_attribute_source(
        no_gc,
        Some(dimensions.map_or(element, |source| &**source)),
    );
    source
}

/// <https://html.spec.whatwg.org/multipage/#select-an-image-source>
pub(crate) fn select_image_source(
    no_gc: &NoGC,
    image: &HTMLImageElement,
) -> Option<(USVString, f64)> {
    let source = update_dimension_attribute_source(no_gc, image);
    let element = source
        .as_ref()
        .map_or(image.upcast::<Element>(), |source| &**source);
    let default_source = if source.is_none() {
        element.get_attribute_string_ref(&local_name!("src"))
    } else {
        None
    }
    .unwrap_or_default();
    let srcset = element
        .get_attribute_string_ref(&local_name!("srcset"))
        .unwrap_or_default();
    let sizes = element
        .get_attribute_string_ref(&local_name!("sizes"))
        .unwrap_or_default();
    select_from_srcset(
        &default_source.value(),
        &srcset.value(),
        &sizes.value(),
        &image.owner_document(),
    )
    .map(|(url, density)| (USVString(url.to_owned()), density))
}

/// <https://html.spec.whatwg.org/multipage/#create-a-source-set>
pub(crate) fn select_from_srcset<'a>(
    default_source: &'a str,
    srcset: &'a str,
    sizes: &str,
    document: &Document,
) -> Option<(&'a str, f64)> {
    let dpr = document
        .window()
        .viewport_details()
        .hidpi_scale_factor
        .get() as f64;
    select_candidate(default_source, srcset, dpr, || {
        let list = if sizes.is_empty() {
            SourceSizeList::empty()
        } else {
            parse_a_sizes_attribute(sizes)
        };
        list.evaluate(document.window().layout().device(), document.quirks_mode())
            .to_f64_px()
    })
}

/// <https://html.spec.whatwg.org/multipage/#select-an-image-source-from-a-source-set>
/// Normalize as we parse. Strict comparisons retain the first URL for each density,
/// so neither a deduplication table nor an owned list of candidates is needed.
pub fn select_candidate<'a>(
    default_source: &'a str,
    srcset: &'a str,
    dpr: f64,
    source_size: impl FnOnce() -> f64,
) -> Option<(&'a str, f64)> {
    let size = std::cell::LazyCell::new(source_size);
    let mut use_default = !default_source.is_empty();
    let mut best = None;
    let mut consider = |url, density| {
        // Prefer the smallest sufficient density, falling back to the largest available.
        if best.is_none_or(|(_, current)| {
            if current < dpr {
                density > current
            } else {
                density >= dpr && density < current
            }
        }) {
            best = Some((url, density));
        }
    };
    for ImageSource { url, descriptor } in parse_a_srcset_attribute(srcset) {
        let density = if let Some(width) = descriptor.width {
            use_default = false;
            width as f64 / *size
        } else {
            let density = descriptor.density.unwrap_or(1.0);
            use_default &= density != 1.0;
            density
        };
        if density == dpr {
            return Some((url, density));
        }
        consider(url, density);
    }
    if use_default {
        consider(default_source, 1.0);
    }
    best
}

/// <https://html.spec.whatwg.org/multipage/#parse-a-sizes-attribute>
pub fn parse_a_sizes_attribute(value: &str) -> SourceSizeList {
    let mut parser = Parser::new(value);
    // FIXME(emilio): why ::empty() instead of ::DEFAULT? Also, what do
    // browsers do regarding quirks-mode in a media list?
    let context = parser_context_for_anonymous_content(
        CssRuleType::Style,
        ParsingMode::empty(),
        &ANONYMOUS_CONTENT_URL_DATA,
    );
    SourceSizeList::parse(&context, &mut parser)
}

/// <https://html.spec.whatwg.org/multipage/#parsing-a-srcset-attribute>
/// Yield borrowed URLs so callers can stop parsing as soon as they find a match.
pub fn parse_a_srcset_attribute(mut input: &str) -> impl Iterator<Item = ImageSource<'_>> {
    std::iter::from_fn(move || {
        loop {
            // Steps 4–6. Commas inside a URL (in particular a data URL) are significant.
            input = input.trim_start_matches(|c: char| c == ',' || c.is_ascii_whitespace());
            if input.is_empty() {
                return None;
            }
            let end = input
                .find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(input.len());
            let (url, remaining) = input.split_at(end);
            input = remaining;
            if url.ends_with(',') {
                return Some(ImageSource {
                    url: url.trim_end_matches(','),
                    descriptor: Descriptor::default(),
                });
            }

            // Step 8. Parenthesized descriptors are invalid, but their internal commas
            // and whitespace must not start new candidates. The tokenizer leaves the
            // parenthesis state on the first closing parenthesis.
            let mut in_parens = false;
            let end = input
                .find(|c| {
                    match c {
                        '(' => in_parens = true,
                        ')' => in_parens = false,
                        ',' if !in_parens => return true,
                        _ => {},
                    }
                    false
                })
                .unwrap_or(input.len());
            let (descriptors, rest) = input.split_at(end);
            input = rest;
            if let Some(descriptor) = parse_descriptors(descriptors) {
                return Some(ImageSource { url, descriptor });
            }
        }
    })
}

/// Steps 9–15. No valid descriptor contains whitespace or parentheses.
fn parse_descriptors(input: &str) -> Option<Descriptor> {
    let mut result = Descriptor::default();
    let mut has_height = false;
    for token in input.split_ascii_whitespace() {
        let suffix = token.chars().next_back()?;
        let number = &token[..token.len() - suffix.len_utf8()];
        match suffix {
            'w' | 'h' if result.density.is_none() && number.bytes().all(|b| b.is_ascii_digit()) => {
                let value = parse_unsigned_integer(number.chars()).ok()?;
                if value == 0 {
                    return None;
                }
                match suffix {
                    'w' if result.width.is_none() => result.width = Some(value),
                    'h' if !has_height => has_height = true,
                    _ => return None,
                }
            },
            'x' if result.width.is_none()
                && result.density.is_none()
                && !has_height
                && is_valid_floating_point_number_string(number) =>
            {
                let density = number.parse::<f64>().ok()?;
                if !density.is_finite() || density < 0.0 {
                    return None;
                }
                result.density = Some(density);
            },
            _ => return None,
        }
    }
    (!has_height || result.width.is_some()).then_some(result)
}

/// Returns true if the given image MIME type is supported.
fn is_supported_image_mime_type(input: &str) -> bool {
    // Remove any leading and trailing HTTP whitespace from input.
    let mime_type = input.trim_matches([' ', '\t', '\r', '\n']);

    // <https://mimesniff.spec.whatwg.org/#mime-type-essence>
    let mime_type_essence = match mime_type.find(';') {
        Some(semi) => mime_type[..semi].trim_end_matches([' ', '\t', '\r', '\n']),
        _ => mime_type,
    };

    // The HTML specification says the type attribute may be present and if present, the value
    // must be a valid MIME type string. However an empty type attribute is implicitly supported
    // to match the behavior of other browsers.
    // <https://html.spec.whatwg.org/multipage/#attr-source-type>
    if mime_type_essence.is_empty() {
        return true;
    }

    SUPPORTED_IMAGE_MIME_TYPES
        .iter()
        .any(|supported| supported.eq_ignore_ascii_case(mime_type_essence))
}
