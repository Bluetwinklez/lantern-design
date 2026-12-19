use std::sync::Arc;

use serde::Deserialize;

use crate::{Document, Story, attrs::imported_type_size};

fn bounded(value: f64, min: f64, max: f64, fallback: f64) -> f64 {
    if value.is_finite() { value.clamp(min, max) } else { fallback }
}

fn inset(value: f64) -> f64 {
    bounded(value, 0.0, crate::attrs::MAX_MEASURE, 4.0)
}

pub(crate) fn optional_insets_from_file<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<[f64; 4]>, D::Error> {
    Option::<[Option<f64>; 4]>::deserialize(d).map(|values| values.map(|values| values.map(|v| v.unwrap_or(4.0))))
}

impl Document {
    /// Repair loaded table measures and discard invalid type size overrides so they inherit.
    pub fn sanitize_table_and_type_sizes(&mut self) {
        let styles = Arc::make_mut(&mut self.styles);
        for chars in styles.paragraph.iter_mut().map(|s| &mut s.chars).chain(styles.character.iter_mut().map(|s| &mut s.chars)) {
            chars.size = chars.size.and_then(imported_type_size);
        }
        for style in &mut styles.cell {
            style.insets = style.insets.map(|values| values.map(inset));
            style.inset_overrides = style.inset_overrides.map(|value| value.filter(|v| v.is_finite()).map(inset));
            style.first_baseline_min = style.first_baseline_min.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 8640.0));
        }
        for story in self.stories.values_mut() {
            sanitize_story(Arc::make_mut(story));
        }
    }
}

fn sanitize_story(story: &mut Story) {
    story.for_each_text_mut(&mut |story| {
        for para in &mut story.paras {
            para.chars.size = para.chars.size.and_then(imported_type_size);
        }
        for run in &mut story.chars {
            run.format.over.size = run.format.over.size.and_then(imported_type_size);
        }
        for table in story.tables.values_mut() {
            let table = Arc::make_mut(table);
            for column in &mut table.columns {
                column.width = bounded(column.width, 3.0, 10_000.0, 72.0);
            }
            for row in &mut table.rows {
                row.height = bounded(row.height, 0.0, 10_000.0, 3.0);
            }
            for cell in &mut table.cells {
                cell.insets = cell.insets.map(inset);
                cell.first_baseline_min = bounded(cell.first_baseline_min, 0.0, 8640.0, 0.0);
            }
        }
        for note in &mut story.endnotes {
            sanitize_story(&mut Arc::make_mut(note).text);
        }
    });
}
