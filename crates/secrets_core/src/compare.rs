//! Comparison of `.env` files by their keys: which key is missing or extra against a reference
//! (normally `.env.example`, the template that documents the variables a project needs).

use std::collections::BTreeSet;

use crate::env_file::ParsedEnv;

/// The keys of one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileKeys {
    pub name: String,
    pub keys: BTreeSet<String>,
}

impl FileKeys {
    pub fn new(name: impl Into<String>, parsed: &ParsedEnv) -> Self {
        Self {
            name: name.into(),
            keys: parsed.keys().map(str::to_string).collect(),
        }
    }
}

/// What a gap means, seen from the reference file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GapKind {
    /// The reference declares the key and this file does not (it "falta").
    Missing,
    /// This file has a key the reference does not declare (it "sobra").
    Extra,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub file: String,
    pub key: String,
    pub kind: GapKind,
}

/// One key across all files: `present[i]` is whether `files[i]` assigns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRow {
    pub key: String,
    pub present: Vec<bool>,
}

/// The result of [`compare`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Comparison {
    /// File names, as given.
    pub files: Vec<String>,
    /// The reference used for the gaps, if any.
    pub reference: Option<String>,
    /// Every key of every file, sorted, with its presence per file.
    pub rows: Vec<KeyRow>,
    /// Missing and extra keys against the reference (empty without one). Ordered by file, then key.
    pub gaps: Vec<Gap>,
}

/// Builds the key × file matrix and, when `reference` names one of `files`, the gaps against it.
pub fn compare(files: &[FileKeys], reference: Option<&str>) -> Comparison {
    let union: BTreeSet<&str> = files
        .iter()
        .flat_map(|f| f.keys.iter().map(String::as_str))
        .collect();
    let rows = union
        .into_iter()
        .map(|key| KeyRow {
            key: key.to_string(),
            present: files.iter().map(|f| f.keys.contains(key)).collect(),
        })
        .collect();

    let mut gaps = Vec::new();
    let reference = reference.and_then(|r| files.iter().find(|f| f.name == r));
    if let Some(reference) = reference {
        for file in files.iter().filter(|f| f.name != reference.name) {
            for key in reference.keys.difference(&file.keys) {
                gaps.push(Gap {
                    file: file.name.clone(),
                    key: key.clone(),
                    kind: GapKind::Missing,
                });
            }
            for key in file.keys.difference(&reference.keys) {
                gaps.push(Gap {
                    file: file.name.clone(),
                    key: key.clone(),
                    kind: GapKind::Extra,
                });
            }
        }
    }

    Comparison {
        files: files.iter().map(|f| f.name.clone()).collect(),
        reference: reference.map(|r| r.name.clone()),
        rows,
        gaps,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env_file::parse;

    fn keys(name: &str, text: &str) -> FileKeys {
        FileKeys::new(name, &parse(text))
    }

    #[test]
    fn missing_and_extra_are_reported_against_the_reference() {
        let files = [
            keys(".env.example", "A=\nB=\nC=\n"),
            keys(".env", "A=1\nB=2\nEXTRA=3\n"),
            keys(".env.local", "A=1\nC=3\n"),
        ];
        let c = compare(&files, Some(".env.example"));
        assert_eq!(c.reference.as_deref(), Some(".env.example"));
        assert_eq!(
            c.gaps,
            vec![
                Gap {
                    file: ".env".into(),
                    key: "C".into(),
                    kind: GapKind::Missing
                },
                Gap {
                    file: ".env".into(),
                    key: "EXTRA".into(),
                    kind: GapKind::Extra
                },
                Gap {
                    file: ".env.local".into(),
                    key: "B".into(),
                    kind: GapKind::Missing
                },
            ]
        );
    }

    #[test]
    fn matrix_marks_holes_for_every_file() {
        let files = [keys("a", "X=1\nY=1\n"), keys("b", "Y=1\nZ=1\n")];
        let c = compare(&files, None);
        let rows: Vec<(&str, Vec<bool>)> = c
            .rows
            .iter()
            .map(|r| (r.key.as_str(), r.present.clone()))
            .collect();
        assert_eq!(
            rows,
            vec![
                ("X", vec![true, false]),
                ("Y", vec![true, true]),
                ("Z", vec![false, true]),
            ]
        );
        assert!(c.gaps.is_empty(), "no reference, no gaps");
        assert!(c.reference.is_none());
    }

    #[test]
    fn unknown_reference_means_no_gaps() {
        let files = [keys(".env", "A=1\n")];
        let c = compare(&files, Some(".env.example"));
        assert!(c.gaps.is_empty());
        assert!(c.reference.is_none());
    }

    #[test]
    fn identical_files_have_no_gaps() {
        let files = [
            keys(".env.example", "A=\n"),
            keys(".env", "A=secreto-falso\n"),
        ];
        assert!(compare(&files, Some(".env.example")).gaps.is_empty());
    }
}
