//! Typed `FilterDef` constructors and `FilterChange` query helpers.

use mv_ext_sdk::v2;
use std::collections::HashMap;

#[must_use]
pub fn filter_header(id: &str, name: &str) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Header as i32,
        name: name.to_owned(),
        ..Default::default()
    }
}

#[must_use]
pub fn filter_separator(id: &str) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Separator as i32,
        ..Default::default()
    }
}

#[must_use]
pub fn filter_text(id: &str, name: &str) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Text as i32,
        name: name.to_owned(),
        ..Default::default()
    }
}

#[must_use]
pub fn filter_select(id: &str, name: &str, options: &[(&str, &str)]) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Select as i32,
        name: name.to_owned(),
        display_values: options
            .iter()
            .map(|(label, _)| (*label).to_owned())
            .collect(),
        values: options.iter().map(|(_, val)| (*val).to_owned()).collect(),
        ..Default::default()
    }
}

#[must_use]
pub fn filter_checkbox(id: &str, name: &str, value: &str) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::CheckBox as i32,
        name: name.to_owned(),
        values: vec![value.to_owned()],
        ..Default::default()
    }
}

#[must_use]
pub fn filter_tristate(id: &str, name: &str, value: &str) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::TriState as i32,
        name: name.to_owned(),
        values: vec![value.to_owned()],
        ..Default::default()
    }
}

#[must_use]
pub fn filter_group(id: &str, name: &str, children: Vec<v2::FilterDef>) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Group as i32,
        name: name.to_owned(),
        children,
        ..Default::default()
    }
}

#[must_use]
pub fn filter_sort(
    id: &str,
    name: &str,
    options: &[(&str, &str)],
    default_index: usize,
    default_asc: bool,
) -> v2::FilterDef {
    v2::FilterDef {
        id: id.to_owned(),
        r#type: v2::FilterType::Sort as i32,
        name: name.to_owned(),
        display_values: options
            .iter()
            .map(|(label, _)| (*label).to_owned())
            .collect(),
        values: options.iter().map(|(_, val)| (*val).to_owned()).collect(),
        metadata: HashMap::from([
            ("default_index".to_owned(), default_index.to_string()),
            ("default_ascending".to_owned(), default_asc.to_string()),
        ]),
        ..Default::default()
    }
}

/// Read-only view over incoming `SearchRequest.filters`.
#[derive(Debug, Clone, Copy)]
pub struct FilterValues<'a> {
    changes: &'a [v2::FilterChange],
}

impl<'a> FilterValues<'a> {
    #[must_use]
    pub fn new(changes: &'a [v2::FilterChange]) -> Self {
        Self { changes }
    }

    #[must_use]
    pub fn text(&self, id: &str) -> Option<&'a str> {
        self.changes.iter().find_map(|c| {
            if c.id == id
                && let Some(v2::filter_change::State::Text(t)) = &c.state
            {
                let trimmed = t.trim();
                return (!trimmed.is_empty()).then_some(trimmed);
            }
            None
        })
    }

    #[must_use]
    pub fn select_index(&self, id: &str) -> Option<usize> {
        self.changes.iter().find_map(|c| {
            if c.id == id
                && let Some(v2::filter_change::State::SelectIndex(idx)) = c.state
            {
                return usize::try_from(idx).ok();
            }
            None
        })
    }

    #[must_use]
    pub fn select_value<'b>(&self, id: &str, options: &[(&str, &'b str)]) -> Option<&'b str> {
        let idx = self.select_index(id)?;
        options.get(idx).map(|(_, v)| *v).filter(|v| !v.is_empty())
    }

    #[must_use]
    pub fn checked(&self, id: &str) -> Option<bool> {
        self.changes.iter().find_map(|c| {
            if c.id == id
                && let Some(v2::filter_change::State::Checked(b)) = c.state
            {
                return Some(b);
            }
            None
        })
    }

    #[must_use]
    pub fn tri_state(&self, id: &str) -> Option<v2::TriState> {
        self.changes.iter().find_map(|c| {
            if c.id == id
                && let Some(v2::filter_change::State::TriState(raw)) = c.state
            {
                return v2::TriState::try_from(raw).ok();
            }
            None
        })
    }

    #[must_use]
    pub fn sort(&self, id: &str) -> Option<(usize, bool)> {
        self.changes.iter().find_map(|c| {
            if c.id == id
                && let Some(v2::filter_change::State::Sort(s)) = &c.state
            {
                return usize::try_from(s.index).ok().map(|i| (i, s.ascending));
            }
            None
        })
    }

    /// Collects suffixes of all `TriState::Include` filters matching `prefix` (e.g. `"genres/"`).
    #[must_use]
    pub fn group_included(&self, prefix: &str) -> Vec<&'a str> {
        self.changes
            .iter()
            .filter_map(|c| {
                let slug = c.id.strip_prefix(prefix)?;
                match c.state {
                    Some(v2::filter_change::State::TriState(raw))
                        if raw == v2::TriState::Include as i32 =>
                    {
                        Some(slug)
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Collects suffixes of all `TriState::Exclude` filters matching `prefix`.
    #[must_use]
    pub fn group_excluded(&self, prefix: &str) -> Vec<&'a str> {
        self.changes
            .iter()
            .filter_map(|c| {
                let slug = c.id.strip_prefix(prefix)?;
                match c.state {
                    Some(v2::filter_change::State::TriState(raw))
                        if raw == v2::TriState::Exclude as i32 =>
                    {
                        Some(slug)
                    }
                    _ => None,
                }
            })
            .collect()
    }

    /// Collects suffixes of all checked checkbox filters matching `prefix`.
    #[must_use]
    pub fn group_checked(&self, prefix: &str) -> Vec<&'a str> {
        self.changes
            .iter()
            .filter_map(|c| {
                let slug = c.id.strip_prefix(prefix)?;
                match c.state {
                    Some(v2::filter_change::State::Checked(true)) => Some(slug),
                    _ => None,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_values_reads_all_variants() {
        let changes = vec![
            v2::FilterChange {
                id: "author".to_owned(),
                state: Some(v2::filter_change::State::Text(" Oda ".to_owned())),
                ..Default::default()
            },
            v2::FilterChange {
                id: "sort".to_owned(),
                state: Some(v2::filter_change::State::Sort(v2::SortSelection {
                    index: 1,
                    ascending: true,
                })),
                ..Default::default()
            },
            v2::FilterChange {
                id: "genres/action".to_owned(),
                state: Some(v2::filter_change::State::TriState(
                    v2::TriState::Include as i32,
                )),
                ..Default::default()
            },
            v2::FilterChange {
                id: "genres/horror".to_owned(),
                state: Some(v2::filter_change::State::TriState(
                    v2::TriState::Exclude as i32,
                )),
                ..Default::default()
            },
            v2::FilterChange {
                id: "tags/12".to_owned(),
                state: Some(v2::filter_change::State::Checked(true)),
                ..Default::default()
            },
        ];

        let fv = FilterValues::new(&changes);
        assert_eq!(fv.text("author"), Some("Oda"));
        assert_eq!(fv.sort("sort"), Some((1, true)));
        assert_eq!(fv.group_included("genres/"), vec!["action"]);
        assert_eq!(fv.group_excluded("genres/"), vec!["horror"]);
        assert_eq!(fv.group_checked("tags/"), vec!["12"]);
    }
}
