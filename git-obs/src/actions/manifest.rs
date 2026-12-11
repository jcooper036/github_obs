use std::collections::BTreeMap;

use serde::Deserialize;

use super::term::{BOLD, GREEN, RED, paint};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub additions: u64,
    pub deletions: u64,
}

impl FileChange {
    fn split(&self) -> (&str, &str) {
        self.path.rsplit_once('/').unwrap_or((".", &self.path))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DirGroup<'a> {
    pub dir: &'a str,
    pub additions: u64,
    pub deletions: u64,
    pub files: Vec<&'a FileChange>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Manifest<'a> {
    pub additions: u64,
    pub deletions: u64,
    pub files: usize,
    pub groups: Vec<DirGroup<'a>>,
}

pub fn group(files: &[FileChange]) -> Manifest<'_> {
    let mut by_dir: BTreeMap<&str, Vec<&FileChange>> = BTreeMap::new();
    for file in files {
        by_dir.entry(file.split().0).or_default().push(file);
    }
    let groups: Vec<DirGroup> = by_dir
        .into_iter()
        .map(|(dir, mut files)| {
            files.sort_by(|a, b| a.path.cmp(&b.path));
            DirGroup {
                dir,
                additions: files.iter().map(|file| file.additions).sum(),
                deletions: files.iter().map(|file| file.deletions).sum(),
                files,
            }
        })
        .collect();
    Manifest {
        additions: groups.iter().map(|group| group.additions).sum(),
        deletions: groups.iter().map(|group| group.deletions).sum(),
        files: files.len(),
        groups,
    }
}

fn counts(additions: u64, deletions: u64) -> String {
    format!(
        "{} {}",
        paint(GREEN, &format!("{:>6}", format!("+{additions}"))),
        paint(RED, &format!("{:<6}", format!("-{deletions}")))
    )
}

pub fn render(manifest: &Manifest) -> Vec<String> {
    let mut lines = Vec::with_capacity(manifest.files + manifest.groups.len() + 1);
    for group in &manifest.groups {
        lines.push(format!(
            "{} {}",
            counts(group.additions, group.deletions),
            paint(BOLD, &format!("{}/", group.dir))
        ));
        for file in &group.files {
            lines.push(format!(
                "{}   {}",
                counts(file.additions, file.deletions),
                file.split().1
            ));
        }
    }
    lines.push(format!(
        "{} {}",
        counts(manifest.additions, manifest.deletions),
        paint(BOLD, &format!("total, files: {}", manifest.files))
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, additions: u64, deletions: u64) -> FileChange {
        FileChange {
            path: path.to_string(),
            additions,
            deletions,
        }
    }

    #[test]
    fn files_group_by_directory_with_totals() {
        let files = [
            file("src/bar/mod.rs", 10, 2),
            file("README.md", 1, 1),
            file("src/main.rs", 4, 0),
            file("src/bar/draw.rs", 30, 5),
        ];
        let manifest = group(&files);
        let dirs: Vec<(&str, u64, u64, usize)> = manifest
            .groups
            .iter()
            .map(|group| {
                (
                    group.dir,
                    group.additions,
                    group.deletions,
                    group.files.len(),
                )
            })
            .collect();
        assert_eq!(
            dirs,
            [(".", 1, 1, 1), ("src", 4, 0, 1), ("src/bar", 40, 7, 2)]
        );
        assert_eq!(manifest.groups[2].files[0].path, "src/bar/draw.rs");
        assert_eq!((manifest.additions, manifest.deletions), (45, 8));
        assert_eq!(manifest.files, 4);
    }

    #[test]
    fn rendering_shows_every_file_directory_and_the_total() {
        let files = [file("src/bar/mod.rs", 10, 2), file("src/main.rs", 4, 0)];
        let lines = render(&group(&files));
        assert_eq!(lines.len(), 5);
        assert!(lines[0].contains("src/") && lines[0].contains("+4"));
        assert!(lines[1].contains("main.rs") && lines[1].contains("-0"));
        assert!(lines[2].contains("src/bar/") && lines[2].contains("+10"));
        assert!(lines[4].contains("+14") && lines[4].contains("-2"));
        assert!(lines[4].contains("files: 2"));
    }
}
