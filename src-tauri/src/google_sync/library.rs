use challa_core::{Snippet, TriggerMode};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
};

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Revision(u64, String);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Record {
    revision: Revision,
    snippet: Option<Snippet>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Snapshot {
    version: u32,
    pub device: String,
    rows: BTreeMap<String, Record>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Library {
    snapshot: Snapshot,
    pub(super) account: Option<String>,
    pub(super) client_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredLibrary {
    Current(Library),
    Legacy(Vec<Snippet>),
}

impl Snapshot {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != 1
            || self.device.is_empty()
            || self.rows.iter().any(|(id, row)| {
                row.revision.1.is_empty()
                    || id.is_empty()
                    || row.snippet.as_ref().is_some_and(|snippet| {
                        snippet.id != *id || crate::validate(snippet, &[]).is_err()
                    })
            })
        {
            return Err("동기화 데이터 형식을 확인해 주세요".into());
        }
        Ok(())
    }
}

impl Library {
    fn new(snippets: Vec<Snippet>, revision: u64) -> Self {
        let device = String::new();
        let rows = snippets
            .into_iter()
            .map(|snippet| {
                (
                    snippet.id.clone(),
                    Record {
                        revision: Revision(revision, device.clone()),
                        snippet: Some(snippet),
                    },
                )
            })
            .collect();
        Self {
            snapshot: Snapshot {
                version: 1,
                device,
                rows,
            },
            account: None,
            client_id: None,
        }
    }

    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        Ok(match crate::storage::load_value(path)? {
            Some(StoredLibrary::Current(library)) => Some(library),
            Some(StoredLibrary::Legacy(snippets)) => Some(Self::new(snippets, 1)),
            None => None,
        })
    }

    pub fn or_default(library: Option<Self>, defaults: Vec<Snippet>) -> Self {
        library.unwrap_or_else(|| Self::new(defaults, 0))
    }

    pub fn prepare_device(&mut self) -> Result<(), String> {
        if self.snapshot.device.is_empty() {
            let device = super::oauth::random_string()?;
            for row in self.snapshot.rows.values_mut() {
                row.revision.1 = device.clone();
            }
            self.snapshot.device = device;
        }
        Ok(())
    }

    pub fn update(&mut self, id: String, snippet: Option<Snippet>) {
        let previous = self
            .snapshot
            .rows
            .values()
            .map(|r| r.revision.0)
            .max()
            .unwrap_or(0);
        let next = previous.saturating_add(1).max(super::now_ms());
        self.snapshot.rows.insert(
            id,
            Record {
                revision: Revision(next, self.snapshot.device.clone()),
                snippet,
            },
        );
    }

    /// A fresh PC should adopt the cloud library without adding its starter examples.
    pub(super) fn clear_untouched_examples(&mut self) {
        self.snapshot.rows.retain(|_, row| row.revision.0 != 0);
    }

    pub(super) fn merge(&mut self, remote: &Snapshot) -> Result<(), String> {
        remote.validate()?;
        for (id, incoming) in &remote.rows {
            match self.snapshot.rows.get(id) {
                Some(local) if local.revision == incoming.revision && local != incoming => {
                    return Err("같은 리비전의 스니펫 내용이 달라요".into());
                }
                Some(local) if local.revision >= incoming.revision => {}
                _ => {
                    self.snapshot.rows.insert(id.clone(), incoming.clone());
                }
            }
        }
        Ok(())
    }

    pub(super) fn authored(&self) -> Snapshot {
        let mut snapshot = self.snapshot.clone();
        snapshot
            .rows
            .retain(|_, row| row.revision.1 == snapshot.device);
        snapshot
    }

    pub fn snippets(&self) -> Vec<Snippet> {
        let mut rows: Vec<_> = self
            .snapshot
            .rows
            .values()
            .filter(|r| r.snippet.is_some())
            .collect();
        rows.sort_by(|a, b| {
            b.revision.cmp(&a.revision).then_with(|| {
                a.snippet
                    .as_ref()
                    .map(|s| &s.id)
                    .cmp(&b.snippet.as_ref().map(|s| &s.id))
            })
        });
        let mut active: Vec<Snippet> = Vec::new();
        let mut conflicts = Vec::new();
        // Only snippets sharing a trigger can conflict, so compare within that group.
        let mut triggers: HashMap<(String, TriggerMode), Vec<Snippet>> = HashMap::new();
        for mut snippet in rows.into_iter().filter_map(|row| row.snippet.clone()) {
            let same_trigger = triggers
                .entry((snippet.keyword.clone(), snippet.trigger_mode))
                .or_default();
            if snippet.enabled && crate::validate(&snippet, same_trigger).is_ok() {
                same_trigger.push(snippet.clone());
                active.push(snippet);
            } else {
                snippet.enabled = false;
                conflicts.push(snippet);
            }
        }
        active.extend(conflicts);
        active
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_storage_migrates_and_fresh_install_adopts_cloud_library() -> Result<(), String> {
        let path = std::env::temp_dir().join(format!(
            "challa-library-{}.dpapi",
            super::super::oauth::random_string()?
        ));
        let saved = Snippet::plain_text("legacy", "기존 항목", ":old", "기존 내용");
        crate::storage::save_value(&path, std::slice::from_ref(&saved))?;
        let mut existing = Library::load(&path)?.ok_or("Missing legacy library")?;
        existing.prepare_device()?;
        assert_eq!(existing.snippets(), vec![saved.clone()]);
        crate::storage::save_value(&path, &existing)?;
        let migrated = Library::load(&path)?.ok_or("Missing migrated library")?;
        std::fs::remove_file(path).map_err(|err| err.to_string())?;
        let mut fresh = Library::new(
            vec![Snippet::plain_text("welcome", "예제", ":example", "예시")],
            0,
        );
        fresh.prepare_device()?;
        fresh.clear_untouched_examples();
        fresh.merge(&migrated.authored())?;
        assert_eq!(fresh.snippets(), vec![saved]);
        Ok(())
    }

    #[test]
    fn a_large_library_is_resolved_quickly() {
        let snippets = (0..10_000)
            .map(|i| {
                Snippet::plain_text(i.to_string(), "이름", format!(":key{}", i % 9_999), "본문")
            })
            .collect();
        let started = std::time::Instant::now();
        let snippets = Library::new(snippets, 1).snippets();
        eprintln!("10,000 snippets resolved in {:?}", started.elapsed());
        assert_eq!(snippets.len(), 10_000);
        assert_eq!(snippets.iter().filter(|s| s.enabled).count(), 9_999);
    }

    #[test]
    fn offline_edits_and_tombstones_converge() -> Result<(), String> {
        let original = Snippet::plain_text("id", "원본", ":original", "원본");
        let mut first = Library::new(vec![original.clone()], 0);
        let mut second = Library::new(vec![original], 0);
        first.prepare_device()?;
        second.prepare_device()?;
        let stale = second.authored();
        first.update("id".into(), None);
        second.update(
            "other".into(),
            Some(Snippet::plain_text("other", "새 항목", ":other", "새 내용")),
        );
        let first_snapshot = first.authored();
        first.merge(&second.authored())?;
        second.merge(&first_snapshot)?;
        first.merge(&stale)?;
        assert_eq!(first.snippets(), second.snippets());
        assert_eq!(
            first
                .snippets()
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>(),
            ["other"]
        );
        Ok(())
    }

    #[test]
    fn concurrent_same_revision_uses_device_and_preserves_keyword_conflicts() -> Result<(), String>
    {
        let mut first = Library::new(vec![], 0);
        let mut second = Library::new(vec![], 0);
        first.snapshot.device = "a".into();
        second.snapshot.device = "b".into();
        for (library, id, text) in [(&mut first, "a", "첫 번째"), (&mut second, "b", "두 번째")]
        {
            for item in [id, "shared"] {
                library.snapshot.rows.insert(
                    item.into(),
                    Record {
                        revision: Revision(10, id.into()),
                        snippet: Some(Snippet::plain_text(item, item, ":same", text)),
                    },
                );
            }
        }
        let first_snapshot = first.authored();
        first.merge(&second.authored())?;
        second.merge(&first_snapshot)?;
        assert_eq!(first.snippets(), second.snippets());
        assert_eq!(first.snippets().len(), 3);
        assert_eq!(first.snippets().iter().filter(|s| s.enabled).count(), 1);
        assert!(first.snippets().iter().any(|s| s.id == "shared"
            && s.content == challa_core::SnippetContent::PlainText("두 번째".into())));
        Ok(())
    }
}
