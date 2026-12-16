use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use lantern_design_compose::Cache;
use lantern_design_doc::{Document, ItemId, SpreadRef};
use lantern_design_geom::Affine;
use lantern_design_pdf::{item_exported, layer_exported, paragraph_heading_level};

use super::{Issue, page_of};

pub const FIRST_HEADING: &str = "The first heading should use heading level 1.";
pub const SKIPPED_HEADING: &str = "This heading skips a level.";

struct StoryHeadings {
    ranges: Vec<Range<usize>>,
    levels: BTreeMap<usize, u16>,
    placed: BTreeMap<usize, (ItemId, Option<usize>)>,
}

/// Check placed headings in the tagged-PDF story order. Each story contributes its
/// headings once, in paragraph order even when the frames are on different pages.
pub fn heading_issues(doc: &Document, cache: &Cache) -> Vec<Issue> {
    if !doc.styles.export_tags.iter().any(|(name, entry)| name.starts_with("p:") && paragraph_heading_level(&entry.tag).is_some()) {
        return Vec::new();
    }
    let mut stories = HashMap::new();
    let mut order = Vec::new();
    for (si, spread) in doc.spreads.iter().enumerate() {
        for layer in doc.layers.iter().rev().filter(|layer| layer_exported(layer)) {
            for item in spread.items.iter().filter(|item| item.layer == layer.id && item_exported(item)) {
                if item.export_options.artifact {
                    continue;
                }
                let Some(frame) = item.text_frame().filter(|frame| frame.options.path.is_none()) else { continue };
                let Some(story) = doc.story(frame.story) else { continue };
                let headings = stories.entry(frame.story).or_insert_with(|| {
                    order.push(frame.story);
                    let levels: BTreeMap<_, _> = story
                        .paras
                        .iter()
                        .enumerate()
                        .filter_map(|(pi, para)| {
                            let tag = doc.styles.export_tag(&para.style, false)?;
                            Some((pi, paragraph_heading_level(&tag.tag)?))
                        })
                        .collect();
                    let ranges = if levels.is_empty() { Vec::new() } else { story.para_ranges() };
                    StoryHeadings { ranges, levels, placed: BTreeMap::new() }
                });
                if headings.levels.is_empty() {
                    continue;
                }
                let composed = cache.get(doc, frame.story, None);
                let Some(text) = composed.frame(item.id) else { continue };
                let page = page_of(doc, SpreadRef::Doc(si), item, Affine::IDENTITY);
                for line in &text.lines {
                    let Some(glyph) = line.glyphs.iter().find(|g| g.visible && g.sx > 0.0 && g.sy > 0.0) else { continue };
                    let byte = glyph.byte.min(story.len());
                    let pi = headings.ranges.partition_point(|range| range.end < byte);
                    if headings.levels.contains_key(&pi) {
                        headings.placed.entry(pi).or_insert((item.id, page));
                    }
                }
            }
        }
    }

    let mut issues = Vec::new();
    let mut previous = None;
    for sid in order {
        let headings = &stories[&sid];
        for (pi, &(item, page)) in &headings.placed {
            let level = headings.levels[pi];
            let warning = match previous {
                None if level != 1 => Some(("firstHeadingLevel", FIRST_HEADING)),
                Some(n) if level > n + 1 => Some(("skippedHeadingLevel", SKIPPED_HEADING)),
                _ => None,
            };
            if let Some((kind, message)) = warning {
                issues.push(Issue { severity: "warning", kind, message: message.into(), item: Some(item.0), page });
            }
            previous = Some(level);
        }
    }
    issues
}

#[cfg(test)]
#[test]
fn preflight_checks_the_order_of_placed_headings_when_requested() {
    use serde_json::json;

    let mut s = crate::Session::new();
    s.execute("file.new", &json!({"pages": 1})).unwrap();
    for (name, tag) in [("Opening", "h2"), ("Detail", "h4")] {
        s.execute("style.paragraph.create", &json!({"name": name})).unwrap();
        s.execute("style.exportTag", &json!({"style": name, "tag": tag})).unwrap();
    }
    let frame = s.execute("frame.create", &json!({"rect": [72, 72, 400, 300], "content": "text", "text": "Opening\nDetail"})).unwrap();
    for (at, style) in [(0, "Opening"), (8, "Detail")] {
        s.execute("text.select", &json!({"story": frame["story"], "anchor": at, "focus": at})).unwrap();
        s.execute("style.paragraph.apply", &json!({"name": style})).unwrap();
    }
    let heading_warnings = |report: serde_json::Value| -> Vec<serde_json::Value> {
        report["issues"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|i| matches!(i["kind"].as_str(), Some("firstHeadingLevel" | "skippedHeadingLevel")))
            .cloned()
            .collect()
    };
    assert!(heading_warnings(s.execute("preflight.run", &json!({})).unwrap()).is_empty());
    let warnings = heading_warnings(s.execute("preflight.run", &json!({"accessibility": true})).unwrap());
    assert_eq!(warnings.len(), 2);
    assert_eq!(warnings[0]["kind"], "firstHeadingLevel");
    assert_eq!(warnings[1]["kind"], "skippedHeadingLevel");
    for warning in warnings {
        assert_eq!(warning["item"], frame["id"]);
        assert_eq!(warning["page"], 0);
    }
    for (name, tag) in [("Opening", "h1"), ("Detail", "h2")] {
        s.execute("style.exportTag", &json!({"style": name, "tag": tag})).unwrap();
    }
    assert!(heading_warnings(s.execute("preflight.run", &json!({"accessibility": true})).unwrap()).is_empty());
}
