//! The manifest of the web client's font subsets (docs/technology.md, section
//! 3.2), as `mix refmd.web_fonts` writes it: each subset's file, SHA-384
//! hash, and code point ranges, and the language whose interface messages it
//! covers, if any. The web client fetches subsets by it (`web/fonts.rs`).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Absent,
    Loading,
    Loaded,
}

struct Subset {
    file: String,
    sha384: String,
    /// The languages whose interface messages use characters in this subset.
    languages: Vec<String>,
    state: State,
}

#[derive(Default)]
pub struct Fonts {
    subsets: Vec<Subset>,
    /// Code point ranges and the subset covering each, sorted by start.
    index: Vec<(u32, u32, usize)>,
    /// Number of subsets currently in [`State::Absent`].
    absent: usize,
}

impl Fonts {
    pub fn parse(manifest: &str) -> Self {
        let mut fonts = Self::default();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(manifest) else {
            return fonts;
        };
        let entries = value["subsets"].as_array().cloned().unwrap_or_default();
        for entry in entries {
            let (Some(file), Some(sha384), Some(ranges)) = (
                entry["file"].as_str(),
                entry["sha384"].as_str(),
                entry["ranges"].as_str(),
            ) else {
                continue;
            };
            let subset = fonts.subsets.len();
            for range in ranges.split(',').filter(|range| !range.is_empty()) {
                let (start, end) = range.split_once('-').unwrap_or((range, range));
                if let (Ok(start), Ok(end)) =
                    (u32::from_str_radix(start, 16), u32::from_str_radix(end, 16))
                {
                    fonts.index.push((start, end, subset));
                }
            }
            let languages = entry["languages"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .filter(|list| !list.is_empty())
                .unwrap_or_else(|| {
                    entry["language"]
                        .as_str()
                        .map(|lang| vec![lang.to_owned()])
                        .unwrap_or_default()
                });
            fonts.subsets.push(Subset {
                file: file.to_owned(),
                sha384: sha384.to_ascii_lowercase(),
                languages,
                state: State::Absent,
            });
            fonts.absent += 1;
        }
        fonts.index.sort_unstable();
        fonts
    }

    /// The subset covering `point`, if any.
    pub fn subset_of(&self, point: u32) -> Option<usize> {
        let position = self.index.partition_point(|(start, _, _)| *start <= point);
        let (start, end, subset) = *self.index.get(position.checked_sub(1)?)?;
        (start..=end).contains(&point).then_some(subset)
    }

    /// Whether the manifest lists no subsets.
    pub fn is_empty(&self) -> bool {
        self.subsets.is_empty()
    }

    /// Whether any manifest subset has not been loaded or started loading yet.
    pub fn has_absent(&self) -> bool {
        self.absent > 0
    }

    /// The file and SHA-384 hash of a subset.
    pub fn source(&self, subset: usize) -> (&str, &str) {
        let subset = &self.subsets[subset];
        (&subset.file, &subset.sha384)
    }

    /// Marks the subsets of the interface's messages in `language` to fetch,
    /// and returns them.
    pub fn wanted_for_language(&mut self, language: &str) -> Vec<usize> {
        let mut wanted = Vec::new();
        for (index, subset) in self.subsets.iter_mut().enumerate() {
            if subset.state == State::Absent && subset.languages.iter().any(|lang| lang == language)
            {
                subset.state = State::Loading;
                self.absent = self.absent.saturating_sub(1);
                wanted.push(index);
            }
        }
        wanted
    }

    /// Records whether a subset was added to the text system; one that was
    /// not is fetched again when its characters are reported again.
    pub fn finished(&mut self, subset: usize, added: bool) {
        let prev = self.subsets[subset].state;
        let next = if added { State::Loaded } else { State::Absent };
        self.subsets[subset].state = next;
        if prev != State::Absent && next == State::Absent {
            self.absent += 1;
        } else if prev == State::Absent && next != State::Absent {
            self.absent = self.absent.saturating_sub(1);
        }
    }

    /// Whether a subset is being fetched.
    pub fn is_loading(&self, subset: usize) -> bool {
        self.subsets
            .get(subset)
            .is_some_and(|subset| subset.state == State::Loading)
    }

    /// The subsets covering these characters that are being fetched.
    pub fn loading(&self, points: impl IntoIterator<Item = u32>) -> Vec<usize> {
        let mut loading: Vec<usize> = points
            .into_iter()
            .filter_map(|point| self.subset_of(point))
            .filter(|subset| self.subsets[*subset].state == State::Loading)
            .collect();
        loading.sort_unstable();
        loading.dedup();
        loading
    }

    /// Marks the subsets to fetch for these characters, and returns them.
    pub fn wanted(&mut self, points: impl IntoIterator<Item = u32>) -> Vec<usize> {
        let mut wanted = Vec::new();
        for point in points {
            if let Some(subset) = self.subset_of(point)
                && self.subsets[subset].state == State::Absent
            {
                self.subsets[subset].state = State::Loading;
                self.absent = self.absent.saturating_sub(1);
                wanted.push(subset);
            }
        }
        wanted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subsets_are_found_by_code_point() {
        let mut fonts = Fonts::parse(
            r#"{"subsets":[
                {"file":"a.otf","sha384":"AA","ranges":"3041-3096,30fc","language":"ja"},
                {"file":"b.otf","sha384":"bb","ranges":"4e00-4e05,4e07"}]}"#,
        );
        assert_eq!(fonts.subset_of(0x3042), Some(0));
        assert_eq!(fonts.subset_of(0x30fc), Some(0));
        assert_eq!(fonts.subset_of(0x4e06), None);
        assert_eq!(fonts.subset_of(0x4e07), Some(1));
        assert_eq!(fonts.subset_of(0x41), None);
        assert!(fonts.has_absent());
        assert_eq!(fonts.wanted([0x3042, 0x3043, 0x4e00]), vec![0, 1]);
        assert!(!fonts.has_absent());
        assert!(fonts.wanted([0x3042]).is_empty(), "already loading");
        assert_eq!(fonts.loading([0x3042, 0x3043, 0x4e00, 0x41]), vec![0, 1]);
        assert!(fonts.is_loading(0) && fonts.is_loading(1));
        assert!(!fonts.is_loading(7), "no such subset");
        fonts.finished(0, true);
        assert!(!fonts.is_loading(0), "added");
        assert!(!fonts.has_absent());
        fonts.finished(1, false);
        assert!(fonts.has_absent());
        assert!(fonts.wanted([0x3042]).is_empty(), "loaded");
        assert_eq!(fonts.wanted([0x4e00]), vec![1], "fetched again");
        assert!(!fonts.has_absent());

        let mut fresh = Fonts::parse(
            r#"{"subsets":[{"file":"a.otf","sha384":"aa","ranges":"3042","language":"ja","languages":["ja","zh-CN"]},
                {"file":"b.otf","sha384":"bb","ranges":"4e00","languages":["zh-CN"]}]}"#,
        );
        assert!(fresh.wanted_for_language("en").is_empty());
        assert_eq!(fresh.wanted_for_language("ja"), vec![0]);
        assert!(
            fresh.wanted_for_language("ja").is_empty(),
            "already loading"
        );
        assert_eq!(fresh.wanted_for_language("zh-CN"), vec![1]);
        assert!(!fresh.is_empty());
        assert!(Fonts::parse(r#"{"subsets":[]}"#).is_empty());
        assert!(Fonts::parse("not a manifest").is_empty());
        assert_eq!(fonts.source(0), ("a.otf", "aa"));
    }
}
