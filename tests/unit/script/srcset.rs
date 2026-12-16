/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use script::test::srcset::{self, Descriptor, ImageSource, select_candidate};

fn parse_a_srcset_attribute(value: &str) -> Vec<ImageSource<'_>> {
    srcset::parse_a_srcset_attribute(value).collect()
}

#[test]
fn no_value() {
    let new_vec = Vec::new();
    assert_eq!(parse_a_srcset_attribute(" ").as_slice(), new_vec);
}

#[test]
fn width_one_value() {
    let first_descriptor = Descriptor {
        width: Some(320),
        density: None,
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let sources = &[first_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 320w").as_slice(),
        sources
    );
}

#[test]
fn width_two_value() {
    let first_descriptor = Descriptor {
        width: Some(320),
        density: None,
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let second_descriptor = Descriptor {
        width: Some(480),
        density: None,
    };
    let second_imagesource = ImageSource {
        url: "medium-image.jpg",
        descriptor: second_descriptor,
    };
    let sources = &[first_imagesource, second_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 320w, medium-image.jpg 480w").as_slice(),
        sources
    );
}

#[test]
fn width_three_value() {
    let first_descriptor = Descriptor {
        width: Some(320),
        density: None,
    };
    let first_imagesource = ImageSource {
        url: "smallImage.jpg",
        descriptor: first_descriptor,
    };
    let second_descriptor = Descriptor {
        width: Some(480),
        density: None,
    };
    let second_imagesource = ImageSource {
        url: "mediumImage.jpg",
        descriptor: second_descriptor,
    };
    let third_descriptor = Descriptor {
        width: Some(800),
        density: None,
    };
    let third_imagesource = ImageSource {
        url: "largeImage.jpg",
        descriptor: third_descriptor,
    };
    let sources = &[first_imagesource, second_imagesource, third_imagesource];
    assert_eq!(
        parse_a_srcset_attribute(
            "smallImage.jpg 320w,
                                        mediumImage.jpg 480w,
                                        largeImage.jpg 800w"
        )
        .as_slice(),
        sources
    );
}

#[test]
fn density_value() {
    let first_descriptor = Descriptor {
        width: None,
        density: Some(1.0),
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let sources = &[first_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 1x").as_slice(),
        sources
    );
}

#[test]
fn without_descriptor() {
    let first_descriptor = Descriptor {
        width: None,
        density: None,
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let sources = &[first_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg").as_slice(),
        sources
    );
}

// Does not parse an ImageSource when both width and density descriptor present
#[test]
fn two_descriptor() {
    let empty_vec = Vec::new();
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 320w 1.1x").as_slice(),
        empty_vec
    );
}

#[test]
fn decimal_descriptor() {
    let first_descriptor = Descriptor {
        width: None,
        density: Some(2.2),
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let sources = &[first_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 2.2x").as_slice(),
        sources
    );
}

#[test]
fn different_descriptor() {
    let first_descriptor = Descriptor {
        width: Some(320),
        density: None,
    };
    let first_imagesource = ImageSource {
        url: "small-image.jpg",
        descriptor: first_descriptor,
    };
    let second_descriptor = Descriptor {
        width: None,
        density: Some(2.2),
    };
    let second_imagesource = ImageSource {
        url: "medium-image.jpg",
        descriptor: second_descriptor,
    };
    let sources = &[first_imagesource, second_imagesource];
    assert_eq!(
        parse_a_srcset_attribute("small-image.jpg 320w, medium-image.jpg 2.2x").as_slice(),
        sources
    );
}

#[test]
fn duplicate_density_keeps_first_candidate() {
    let source = "first.jpg 2x, duplicate.jpg 2x, large.jpg 3x";

    assert_eq!(select_candidate("", source, 2.0, || panic!("sizes should be lazy")), Some(("first.jpg", 2.0)));
    assert_eq!(select_candidate("", source, 1.5, || panic!("sizes should be lazy")), Some(("first.jpg", 2.0)));
    assert_eq!(select_candidate("", source, 4.0, || panic!("sizes should be lazy")), Some(("large.jpg", 3.0)));
}

#[test]
fn default_source_is_used_only_without_a_one_x_candidate() {
    assert_eq!(
        select_candidate("default.jpg", "large.jpg 2x", 1.0, || 100.0),
        Some(("default.jpg", 1.0))
    );
    assert_eq!(
        select_candidate("default.jpg", "one.jpg 1x, large.jpg 2x", 1.0, || 100.0),
        Some(("one.jpg", 1.0))
    );
}

#[test]
fn width_descriptors_evaluate_sizes_lazily_and_select_by_density() {
    assert_eq!(
        select_candidate("", "small.jpg 400w, large.jpg 800w", 1.5, || 400.0),
        Some(("large.jpg", 2.0))
    );
    assert_eq!(
        select_candidate("", "small.jpg 400w", 1.0, || 400.0),
        Some(("small.jpg", 1.0))
    );
}

#[test]
fn parser_skips_invalid_descriptors_and_keeps_data_url_commas() {
    let sources = parse_a_srcset_attribute(
        "data:image/png;base64,AAAA 1x, invalid.jpg 2x 3x, valid.jpg 2x",
    );

    assert_eq!(sources.len(), 2);
    assert_eq!(sources[0].url, "data:image/png;base64,AAAA");
    assert_eq!(sources[0].descriptor.density, Some(1.0));
    assert_eq!(sources[1].url, "valid.jpg");
}
