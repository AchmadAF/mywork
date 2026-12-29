//! Git, through the `git` program and the user's own configuration.

use std::{path::Path, process::Command};

use anyhow::{Context, Result, anyhow, bail};
use ruang_proto::{GitChange, GitFile, GitStatus, Worktree};

/// Diffs beyond this are cut, as nobody reads them and they would fill memory.
const MAX_DIFF: usize = 4 << 20;

fn command(dir: &str) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        // Looking must not take the lock an agent's own git may need.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn git(dir: &str, args: &[&str]) -> Result<String> {
    let output = command(dir).args(args).output().context("could not run git")?;
    if !output.status.success() {
        let text = [output.stderr, output.stdout].concat();
        bail!("git {}: {}", args[0], String::from_utf8_lossy(&text).trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn status(dir: &str) -> Result<GitStatus> {
    let Ok(root) = git(dir, &["rev-parse", "--show-toplevel"]) else {
        return Ok(GitStatus::default());
    };
    let root = root.trim_end().to_owned();
    let text =
        git(&root, &["status", "--porcelain=v1", "-z", "--branch", "--untracked-files=all"])?;
    let mut status = GitStatus { repository: true, root, ..GitStatus::default() };
    let mut records = text.split('\0');
    while let Some(record) = records.next() {
        if let Some(branch) = record.strip_prefix("## ") {
            let branch = branch.strip_prefix("No commits yet on ").unwrap_or(branch);
            status.branch = branch.split("...").next().unwrap_or(branch).to_owned();
            continue;
        }
        let Some((code, path)) = record.split_at_checked(3) else { continue };
        let change = match &code.as_bytes()[..2] {
            b"??" => GitChange::Untracked,
            b"DD" | b"AA" | [b'U', _] | [_, b'U'] => GitChange::Conflicted,
            [b'R', _] | [_, b'R'] => {
                // The name it had before follows as a record of its own.
                records.next();
                GitChange::Renamed
            }
            [b'D', _] | [_, b'D'] => GitChange::Deleted,
            [b'A', _] | [_, b'A'] => GitChange::Added,
            _ => GitChange::Modified,
        };
        status.files.push(GitFile { path: path.to_owned(), change });
    }
    Ok(status)
}

/// What the working tree of `dir` holds beyond `base`, new files included.
pub fn diff(dir: &str, base: Option<&str>, file: Option<&str>) -> Result<String> {
    let status = status(dir)?;
    if !status.repository {
        bail!("{dir} is not in a git repository");
    }
    let root = &status.root;
    let has_commits = git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_ok();
    let mut text = String::new();
    if has_commits || base.is_some() {
        let mut args = vec!["diff", "--no-color", "--no-ext-diff", base.unwrap_or("HEAD"), "--"];
        args.extend(file);
        text = git(root, &args)?;
    }
    for new in &status.files {
        let unknown = new.change == GitChange::Untracked
            || (!has_commits && base.is_none() && new.change == GitChange::Added);
        if text.len() > MAX_DIFF {
            break;
        }
        if unknown && file.is_none_or(|file| file == new.path) {
            // Exits with 1, as the two differ.
            let output = command(root)
                .args(["diff", "--no-color", "--no-ext-diff", "--no-index", "--", "/dev/null"])
                .arg(&new.path)
                .output()?;
            text.push_str(&String::from_utf8_lossy(&output.stdout));
        }
    }
    if text.len() > MAX_DIFF {
        let end = text.floor_char_boundary(MAX_DIFF);
        text.truncate(end);
        text.push_str("\n... the rest of this diff is too long to show\n");
    }
    Ok(text)
}

/// Commits everything in the working tree.
pub fn commit(dir: &str, message: &str) -> Result<String> {
    if message.trim().is_empty() {
        bail!("the commit message is empty");
    }
    let status = status(dir)?;
    if status.files.iter().any(|file| file.change == GitChange::Conflicted) {
        bail!("resolve the conflicts first");
    }
    if status.files.is_empty() {
        bail!("there is nothing to commit");
    }
    git(&status.root, &["add", "--all"])?;
    git(&status.root, &["commit", "--quiet", "-m", message])?;
    head(&status.root)
}

pub fn head(dir: &str) -> Result<String> {
    Ok(git(dir, &["rev-parse", "HEAD"])?.trim().to_owned())
}

pub fn branches(dir: &str) -> Result<Vec<String>> {
    let text = git(dir, &["branch", "--format=%(refname:short)", "--sort=-committerdate"])?;
    Ok(text.lines().map(str::to_owned).collect())
}

pub fn init(dir: &str) -> Result<()> {
    git(dir, &["init", "--quiet"]).map(|_| ())
}

/// Creates `branch` from what `project` has checked out, in a new worktree
/// under `parent`.
pub fn add_worktree(project: &str, parent: &Path, branch: &str) -> Result<Worktree> {
    git(project, &["check-ref-format", "--branch", branch])
        .map_err(|_| anyhow!("\"{branch}\" can't be the name of a branch"))?;
    let root = git(project, &["rev-parse", "--show-toplevel"])
        .map_err(|_| anyhow!("{project} is not in a git repository"))?;
    let root = root.trim_end();
    let base_commit = head(root)
        .map_err(|_| anyhow!("the repository has no commits yet; make a first commit"))?;
    let base = git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"])
        .map_err(|_| anyhow!("the project has no branch checked out"))?;

    let name = Path::new(root).file_name().unwrap_or_default().to_string_lossy();
    let folder = parent.join(format!("{name}-{}", branch.replace(['/', '\\', ':'], "-")));
    std::fs::create_dir_all(parent)?;
    let folder = (1..100)
        .map(|n| if n == 1 { folder.clone() } else { parent.join(format!("{name}-{n}-{branch}")) })
        .find(|folder| !folder.exists())
        .context("too many worktrees have this name")?;
    let path = folder.to_str().context("the worktree's path is not text")?.to_owned();
    git(root, &["worktree", "add", "--quiet", "-b", branch, &path, &base_commit])?;
    Ok(Worktree { path, branch: branch.to_owned(), base: base.trim().to_owned(), base_commit })
}

/// What removing a worktree would lose, in words, or `None` for nothing.
pub fn unmerged_work(project: &str, tree: &Worktree) -> Result<Option<String>> {
    let mut lost = Vec::new();
    if Path::new(&tree.path).exists() {
        let files = status(&tree.path)?.files.len();
        if files > 0 {
            lost.push(format!("{files} uncommitted files"));
        }
    }
    let range = format!("{}..{}", tree.base, tree.branch);
    let commits = git(project, &["rev-list", "--count", &range])?;
    if commits.trim() != "0" {
        lost.push(format!("{} unmerged commits", commits.trim()));
    }
    Ok((!lost.is_empty()).then(|| lost.join(" and ")))
}

pub fn remove_worktree(project: &str, tree: &Worktree) -> Result<()> {
    if Path::new(&tree.path).exists() {
        git(project, &["worktree", "remove", "--force", &tree.path])?;
    } else {
        git(project, &["worktree", "prune"])?;
    }
    if git(project, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", tree.branch)])
        .is_ok()
    {
        git(project, &["branch", "--quiet", "-D", &tree.branch])?;
    }
    Ok(())
}

/// Merges a worktree's branch into the branch it started from, which must be
/// checked out in the project. Leaves nothing half merged.
pub fn merge(project: &str, tree: &Worktree) -> Result<String> {
    if !status(&tree.path)?.files.is_empty() {
        bail!("commit the session's changes first");
    }
    let current = status(project)?;
    if current.branch != tree.base {
        bail!("the project is on {}; switch it to {} first", current.branch, tree.base);
    }
    let message = format!("Merge branch '{}' into {}", tree.branch, tree.base);
    if let Err(error) = git(project, &["merge", "--no-ff", "-m", &message, &tree.branch]) {
        let conflicts: Vec<String> = status(project)?
            .files
            .into_iter()
            .filter(|file| file.change == GitChange::Conflicted)
            .map(|file| file.path)
            .collect();
        if conflicts.is_empty() {
            return Err(error);
        }
        git(project, &["merge", "--abort"])?;
        bail!("both sides changed {}; nothing was merged", conflicts.join(", "));
    }
    head(project)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    struct Repo {
        dir: tempfile::TempDir,
    }

    impl Repo {
        fn new() -> Self {
            let repo = Self { dir: tempfile::tempdir().unwrap() };
            fs::create_dir(repo.dir.path().join("app")).unwrap();
            git(&repo.path(), &["init", "--quiet", "-b", "main"]).unwrap();
            for (key, value) in [
                ("user.name", "Test"),
                ("user.email", "test@example.com"),
                ("commit.gpgsign", "false"),
                ("core.autocrlf", "false"),
            ] {
                git(&repo.path(), &["config", key, value]).unwrap();
            }
            repo.write("a.txt", "one\n");
            commit(&repo.path(), "first").unwrap();
            repo
        }

        fn path(&self) -> String {
            self.dir.path().join("app").to_str().unwrap().to_owned()
        }

        fn write(&self, name: &str, text: &str) {
            fs::write(Path::new(&self.path()).join(name), text).unwrap();
        }

        fn worktree(&self, branch: &str) -> Worktree {
            add_worktree(&self.path(), &self.dir.path().join("trees"), branch).unwrap()
        }
    }

    #[test]
    fn a_folder_outside_git_is_not_an_error() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!status(dir.path().to_str().unwrap()).unwrap().repository);
    }

    #[test]
    fn lists_and_shows_changes() {
        let repo = Repo::new();
        repo.write("a.txt", "two\n");
        repo.write("new file.txt", "fresh\n");
        let status = status(&repo.path()).unwrap();
        assert_eq!(status.branch, "main");
        assert_eq!(
            status.files,
            [
                GitFile { path: "a.txt".into(), change: GitChange::Modified },
                GitFile { path: "new file.txt".into(), change: GitChange::Untracked },
            ]
        );
        let all = diff(&repo.path(), None, None).unwrap();
        assert!(all.contains("-one\n+two") && all.contains("+fresh"), "{all}");
        let one = diff(&repo.path(), None, Some("new file.txt")).unwrap();
        assert!(!one.contains("two") && one.contains("+fresh"), "{one}");
    }

    #[test]
    fn a_new_repository_shows_its_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        init(path).unwrap();
        fs::write(dir.path().join("x"), "hello\n").unwrap();
        assert!(diff(path, None, None).unwrap().contains("+hello"));
        let error = add_worktree(path, dir.path(), "try").unwrap_err();
        assert!(error.to_string().contains("no commits"), "{error}");
    }

    #[test]
    fn merges_a_worktree_back() {
        let repo = Repo::new();
        let tree = repo.worktree("feat/login");
        assert_eq!(unmerged_work(&repo.path(), &tree).unwrap(), None);

        fs::write(Path::new(&tree.path).join("login.txt"), "in\n").unwrap();
        assert_eq!(
            unmerged_work(&repo.path(), &tree).unwrap().as_deref(),
            Some("1 uncommitted files")
        );
        assert!(merge(&repo.path(), &tree).is_err(), "merged without the uncommitted file");

        commit(&tree.path, "login").unwrap();
        assert_eq!(
            unmerged_work(&repo.path(), &tree).unwrap().as_deref(),
            Some("1 unmerged commits")
        );
        let changes = diff(&tree.path, Some(&tree.base_commit), None).unwrap();
        assert!(changes.contains("+in"), "{changes}");

        merge(&repo.path(), &tree).unwrap();
        assert!(Path::new(&repo.path()).join("login.txt").exists());
        assert_eq!(unmerged_work(&repo.path(), &tree).unwrap(), None);
        remove_worktree(&repo.path(), &tree).unwrap();
        assert!(!Path::new(&tree.path).exists());
        assert_eq!(branches(&repo.path()).unwrap(), ["main"]);
    }

    #[test]
    fn a_conflict_leaves_the_project_as_it_was() {
        let repo = Repo::new();
        let tree = repo.worktree("edit");
        fs::write(Path::new(&tree.path).join("a.txt"), "theirs\n").unwrap();
        commit(&tree.path, "theirs").unwrap();
        repo.write("a.txt", "ours\n");
        commit(&repo.path(), "ours").unwrap();

        let error = merge(&repo.path(), &tree).unwrap_err().to_string();
        assert!(error.contains("a.txt"), "{error}");
        assert!(status(&repo.path()).unwrap().files.is_empty());
        let text = fs::read_to_string(Path::new(&repo.path()).join("a.txt")).unwrap();
        assert_eq!(text, "ours\n");
    }

    #[test]
    fn branch_names_are_checked() {
        let repo = Repo::new();
        let error = add_worktree(&repo.path(), repo.dir.path(), "--force").unwrap_err();
        assert!(error.to_string().contains("branch"), "{error}");
    }
}
