//! On-disk residue of retired features.
//!
//! A feature that is removed can leave data behind on machines that ran a build with it. That
//! data is the user's: it is **renamed, never deleted** (an empty directory, holding nothing, is
//! simply removed), and every action is reported once so a support look at the log explains it.
//!
//! - B3: RemoteUpdate-v2 — `remote-update-journal/`, `remote-update-authority/`. Its three
//!   gates were compile-time `false` in every release; only a 2026-07-23 development snapshot ran
//!   it. The startup recovery that resolved its journals, the pending-receipt settlement after a
//!   core start and the "is this key writable" check on every subscription overwrite existed only
//!   to guard this residue — they went with V2.
//! - B5: the hand-placed rule-file capability (#12) — `rulesets.json`,
//!   `prism/*.prism.yaml`, `prism/overrides/`, `prism/extensions.json`. These were the four inputs
//!   the assembly read on top of the subscription; once renamed, nothing can fold them back in.

use std::io;
use std::path::{Path, PathBuf};

/// What happened to one residue path.
#[derive(Debug, PartialEq, Eq)]
pub enum Archived {
    /// Nothing there.
    Absent,
    /// An empty directory, removed.
    RemovedEmpty,
    /// Renamed to this path.
    Renamed(PathBuf),
}

/// The first free `<path>.legacy-disabled[.<n>]`.
fn archive_target(path: &Path) -> PathBuf {
    let base = format!("{}.legacy-disabled", path.display());
    let mut candidate = PathBuf::from(&base);
    let mut n = 1;
    while candidate.exists() {
        candidate = PathBuf::from(format!("{base}.{n}"));
        n += 1;
    }
    candidate
}

/// Retire one file or directory: remove it if it is an empty directory, otherwise rename it to
/// `<name>.legacy-disabled` (numbered if that is taken).
///
/// # Errors
/// The I/O error of the removal / rename.
pub fn archive(path: &Path) -> io::Result<Archived> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Archived::Absent),
        Err(e) => return Err(e),
    };
    if meta.is_dir() && std::fs::read_dir(path)?.next().is_none() {
        std::fs::remove_dir(path)?;
        return Ok(Archived::RemovedEmpty);
    }
    let target = archive_target(path);
    std::fs::rename(path, &target)?;
    Ok(Archived::Renamed(target))
}

/// RemoteUpdate-v2 residue under the app data dir.
#[must_use]
pub fn archive_remote_update_v2(app_data_dir: &Path) -> Vec<(PathBuf, io::Result<Archived>)> {
    ["remote-update-journal", "remote-update-authority"]
        .iter()
        .map(|name| {
            let path = app_data_dir.join(name);
            let result = archive(&path);
            (path, result)
        })
        .collect()
}

/// The four inputs of the retired hand-placed rule-file capability.
///
/// Run before `PrismState::new`, so no later step can rebuild `extensions.json` from them.
#[must_use]
pub fn archive_legacy_rule_files(app_data_dir: &Path) -> Vec<(PathBuf, io::Result<Archived>)> {
    let prism = app_data_dir.join("prism");
    let mut paths = vec![
        app_data_dir.join("rulesets.json"),
        prism.join("extensions.json"),
        prism.join("overrides"),
    ];
    let mut rule_files: Vec<PathBuf> = std::fs::read_dir(&prism)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".prism.yaml"))
        })
        .collect();
    rule_files.sort();
    paths.extend(rule_files);
    paths
        .into_iter()
        .map(|path| {
            let result = archive(&path);
            (path, result)
        })
        .collect()
}

/// `name` 是不是 `<base>.legacy-disabled` 或其编号变体 `<base>.legacy-disabled.<n>`(见 [`archive_target`])。
fn archive_base(name: &str) -> Option<&str> {
    let (base, rest) = name.split_once(".legacy-disabled")?;
    let numbered = rest
        .strip_prefix('.')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    (rest.is_empty() || numbered).then_some(base)
}

/// ⭐ 旧 Prism 手放规则文件的归档(B5)**不导入、删除**。
///
/// 只删 B5 那四类归档的确切名字(含重名时的编号变体;`overrides` 是目录,整个删):
/// `rulesets.json`、`prism/extensions.json`、`prism/overrides`、`prism/*.prism.yaml`。
/// `prism/` 里智能选择在用的 `smart.toml`、`groups.json`、`smart_history*` 不动;
/// B3(RemoteUpdate)的归档不在范围内,也不动。
#[must_use]
pub fn purge_legacy_rule_file_archives(app_data_dir: &Path) -> Vec<(PathBuf, io::Result<()>)> {
    let prism = app_data_dir.join("prism");
    let mut targets: Vec<PathBuf> = Vec::new();
    let names_in = |dir: &Path| -> Vec<(PathBuf, String)> {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_owned();
                Some((entry.path(), name))
            })
            .collect()
    };
    for (path, name) in names_in(app_data_dir) {
        if archive_base(&name) == Some("rulesets.json") {
            targets.push(path);
        }
    }
    for (path, name) in names_in(&prism) {
        if archive_base(&name).is_some_and(|base| {
            base == "extensions.json" || base == "overrides" || base.ends_with(".prism.yaml")
        }) {
            targets.push(path);
        }
    }
    targets.sort();
    targets
        .into_iter()
        .map(|path| {
            let result = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(&path),
                Ok(_) => std::fs::remove_file(&path),
                Err(e) => Err(e),
            };
            (path, result)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// ⭐ 判据:残留被**改名**而不是删除;空目录移除;没有就什么都不做;重名时编号。
    /// 写回「改成删除」⇒ 红。
    #[test]
    fn residue_is_renamed_not_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("remote-update-journal");
        std::fs::create_dir(&journal).unwrap();
        std::fs::write(journal.join("abc.journal.json"), b"{}").unwrap();
        let authority = dir.path().join("remote-update-authority");
        std::fs::create_dir(&authority).unwrap();

        let results = archive_remote_update_v2(dir.path());
        let journal_to = dir.path().join("remote-update-journal.legacy-disabled");
        assert_eq!(
            results[0].1.as_ref().unwrap(),
            &Archived::Renamed(journal_to.clone())
        );
        assert!(
            journal_to.join("abc.journal.json").is_file(),
            "the data survives"
        );
        assert!(!journal.exists());
        assert_eq!(results[1].1.as_ref().unwrap(), &Archived::RemovedEmpty);
        assert!(!authority.exists());

        // second run: nothing left to do
        let again = archive_remote_update_v2(dir.path());
        assert!(again
            .iter()
            .all(|(_, r)| r.as_ref().unwrap() == &Archived::Absent));
    }

    /// ⭐ 判据(迁移那一半):四类输入全部改名,内容原样;无关文件(`smart.toml`)不动;
    /// 第二次启动什么都不做。写回「不归档 `*.prism.yaml`」⇒ 红。
    #[test]
    fn rule_file_inputs_are_archived_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let prism = dir.path().join("prism");
        std::fs::create_dir_all(prism.join("overrides")).unwrap();
        std::fs::write(dir.path().join("rulesets.json"), b"{\"entries\":[]}").unwrap();
        std::fs::write(prism.join("extensions.json"), b"{}").unwrap();
        std::fs::write(prism.join("overrides").join("meta.json"), b"{}").unwrap();
        std::fs::write(prism.join("ads.prism.yaml"), b"rules: []").unwrap();
        std::fs::write(prism.join("smart.toml"), b"x = 1").unwrap();

        let results = archive_legacy_rule_files(dir.path());
        let renamed = results
            .iter()
            .filter(|(_, r)| matches!(r.as_ref().unwrap(), Archived::Renamed(_)))
            .count();
        assert_eq!(renamed, 4, "{results:?}");
        assert!(dir.path().join("rulesets.json.legacy-disabled").is_file());
        assert!(prism.join("extensions.json.legacy-disabled").is_file());
        assert!(prism
            .join("overrides.legacy-disabled")
            .join("meta.json")
            .is_file());
        assert_eq!(
            std::fs::read(prism.join("ads.prism.yaml.legacy-disabled")).unwrap(),
            b"rules: []"
        );
        assert!(
            prism.join("smart.toml").is_file(),
            "Smart selection keeps its config"
        );

        let again = archive_legacy_rule_files(dir.path());
        assert!(again
            .iter()
            .all(|(_, r)| r.as_ref().unwrap() == &Archived::Absent));
    }

    /// ⭐ 接线那条腿:上面两条证明「函数对」,证明不了「启动真的调了它」。
    /// 而且顺序有要求 —— 在 `PrismState::new` 之前(那之后的代码曾经会从遗留文件重建 manifest)。
    /// 写回「删掉 lib.rs 里那次调用」或「挪到 PrismState::new 之后」⇒ 红。
    #[test]
    fn setup_archives_retired_data_before_prism_state_exists() {
        let lib = include_str!("../lib.rs");
        let setup = lib
            .find("pub fn run()")
            .expect("找不到 run() —— 判据自己瞎了");
        let body = &lib[setup..];
        let v2 = body
            .find("la::archive_remote_update_v2(")
            .expect("启动没有归档 RemoteUpdate-v2 遗留");
        let rules = body
            .find("la::archive_legacy_rule_files(")
            .expect("启动没有归档手放规则文件遗留");
        let prism = body
            .find("prism::PrismState::new(")
            .expect("找不到 PrismState::new —— 判据自己瞎了");
        assert!(
            v2 < prism && rules < prism,
            "归档必须在 PrismState::new 之前"
        );
    }

    #[test]
    fn an_existing_archive_is_never_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("rulesets.json");
        std::fs::write(dir.path().join("rulesets.json.legacy-disabled"), b"old").unwrap();
        std::fs::write(&file, b"new").unwrap();
        let target = match archive(&file).unwrap() {
            Archived::Renamed(t) => t,
            other => panic!("{other:?}"),
        };
        assert_eq!(target, dir.path().join("rulesets.json.legacy-disabled.1"));
        assert_eq!(
            std::fs::read(dir.path().join("rulesets.json.legacy-disabled")).unwrap(),
            b"old"
        );
        assert_eq!(std::fs::read(target).unwrap(), b"new");
    }

    /// ⭐ 只删 B5 那四类归档(含编号变体、目录);智能选择的文件、B3 的归档、名字只是相似的都不动。
    /// ⛔ 回写对照:按前缀粗删(连 `smart.toml` / B3 归档一起删)或漏删编号变体 ⇒ 红。
    #[test]
    fn only_the_rule_file_archives_are_purged() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let prism = root.join("prism");
        std::fs::create_dir_all(prism.join("overrides.legacy-disabled")).unwrap();
        std::fs::write(prism.join("overrides.legacy-disabled").join("a.yaml"), b"x").unwrap();
        for file in [
            root.join("rulesets.json.legacy-disabled"),
            root.join("rulesets.json.legacy-disabled.1"),
            prism.join("extensions.json.legacy-disabled"),
            prism.join("ads.prism.yaml.legacy-disabled"),
            prism.join("ads.prism.yaml.legacy-disabled.2"),
            // 不该删的
            prism.join("smart.toml"),
            prism.join("groups.json"),
            prism.join("smart_history.json"),
            root.join("remote-update-journal.legacy-disabled"),
            root.join("rulesets.json.legacy-disabled.bak"),
            root.join("rulesets.json"),
        ] {
            std::fs::write(file, b"x").unwrap();
        }
        let purged = purge_legacy_rule_file_archives(root);
        assert_eq!(purged.len(), 6, "{purged:?}");
        assert!(purged.iter().all(|(_, r)| r.is_ok()));
        assert!(!prism.join("overrides.legacy-disabled").exists());
        assert!(!root.join("rulesets.json.legacy-disabled.1").exists());
        assert!(!prism.join("ads.prism.yaml.legacy-disabled.2").exists());
        for kept in [
            prism.join("smart.toml"),
            prism.join("groups.json"),
            prism.join("smart_history.json"),
            root.join("remote-update-journal.legacy-disabled"),
            root.join("rulesets.json.legacy-disabled.bak"),
            root.join("rulesets.json"),
        ] {
            assert!(kept.exists(), "{} 不该被删", kept.display());
        }
    }
}
