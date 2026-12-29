//! Paths as text in the form of the host they are on, which is often not the
//! form of this device.

fn is_windows(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':') || path.starts_with("\\\\")
}

fn is_separator(path: &str) -> impl Fn(char) -> bool + use<> {
    let windows = is_windows(path);
    move |c| c == '/' || (windows && c == '\\')
}

pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || is_windows(path)
}

pub fn join(folder: &str, name: &str) -> String {
    if folder.ends_with(is_separator(folder)) {
        return format!("{folder}{name}");
    }
    let separator = if is_windows(folder) { '\\' } else { '/' };
    format!("{folder}{separator}{name}")
}

/// The last part of a path, or all of a root.
pub fn name(path: &str) -> &str {
    let trimmed = path.trim_end_matches(is_separator(path));
    match trimmed.rfind(is_separator(path)) {
        Some(at) => &trimmed[at + 1..],
        None if trimmed.is_empty() => path,
        None => trimmed,
    }
}

pub fn parent(path: &str) -> Option<&str> {
    let trimmed = path.trim_end_matches(is_separator(path));
    let at = trimmed.rfind(is_separator(path))?;
    // A root keeps its separator.
    let is_root = at == 0 || trimmed[..at].ends_with(':');
    Some(&trimmed[..if is_root { at + 1 } else { at }])
}

/// `path` as seen from `folder`, or `None` when it is elsewhere.
pub fn relative<'a>(folder: &str, path: &'a str) -> Option<&'a str> {
    let folder = folder.trim_end_matches(is_separator(folder));
    let rest = path.strip_prefix(folder)?;
    if rest.is_empty() {
        return Some(rest);
    }
    rest.strip_prefix(is_separator(path))
}

/// Whether two paths from different programs name one place.
pub fn same(a: &str, b: &str) -> bool {
    if is_windows(a) && is_windows(b) {
        let plain = |path: &str| path.replace('/', "\\").trim_end_matches('\\').to_lowercase();
        return plain(a) == plain(b);
    }
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// Names a folder the same for Windows and for the WSL on it, which sees the
/// drives below `/mnt`.
pub fn on_this_device(path: &str) -> String {
    let drive = path.strip_prefix("/mnt/").and_then(|rest| {
        let (drive, rest) = rest.split_once('/').unwrap_or((rest, ""));
        (drive.len() == 1).then(|| format!("{drive}:\\{rest}"))
    });
    match drive {
        Some(path) => path.replace('/', "\\").to_lowercase(),
        None if is_windows(path) => path.replace('/', "\\").to_lowercase(),
        None => path.to_owned(),
    }
}

/// Makes a path written in some output absolute.
pub fn resolve(folder: &str, home: &str, path: &str) -> String {
    let path = match path.strip_prefix('~') {
        Some("") => return home.to_owned(),
        Some(rest) if rest.starts_with(['/', '\\']) => return join(home, &rest[1..]),
        _ => path,
    };
    if is_absolute(path) {
        return path.to_owned();
    }
    let mut result = folder.to_owned();
    let windows = is_windows(folder);
    for part in path.split(|c| c == '/' || (windows && c == '\\')) {
        match part {
            "" | "." => {}
            ".." => result = parent(&result).unwrap_or(&result).to_owned(),
            part => result = join(&result, part),
        }
    }
    result
}

/// A place in a file, with zero-based line and column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Place {
    pub line: u32,
    pub column: u32,
}

/// Splits what compilers print, such as `src/main.rs:12:5` or
/// `src\main.rs(12,5)`, into the path and the place.
pub fn split_place(text: &str) -> (&str, Option<Place>) {
    let place = |line: u32, column: u32| Place {
        line: line.saturating_sub(1),
        column: column.saturating_sub(1),
    };
    if let Some((path, rest)) = text.strip_suffix(')').and_then(|text| text.rsplit_once('(')) {
        let mut numbers = rest.split(',').map(|number| number.trim().parse().ok());
        if let Some(Some(line)) = numbers.next() {
            return (path, Some(place(line, numbers.next().flatten().unwrap_or(1))));
        }
    }
    let text = text.trim_end_matches(':');
    let number = |text: &str| -> Option<(usize, u32)> {
        let (path, number) = text.rsplit_once(':')?;
        Some((path.len(), number.parse().ok()?))
    };
    match number(text) {
        Some((end, last)) => match number(&text[..end]) {
            Some((start, line)) => (&text[..start], Some(place(line, last))),
            None => (&text[..end], Some(place(last, 1))),
        },
        None => (text, None),
    }
}

/// The editor's name for the language of a file.
pub fn language(path: &str) -> &'static str {
    let name = name(path).to_lowercase();
    match name.as_str() {
        "makefile" | "gnumakefile" => return "make",
        "cmakelists.txt" => return "cmake",
        "cargo.lock" | "poetry.lock" => return "toml",
        ".bashrc" | ".profile" | ".zshrc" | ".bash_profile" => return "bash",
        _ => {}
    }
    match name.rsplit_once('.').map_or("", |(_, extension)| extension) {
        "rs" => "rust",
        "js" | "mjs" | "cjs" | "jsx" => "javascript",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "tsx",
        "json" | "jsonc" | "json5" => "json",
        "toml" => "toml",
        "yaml" | "yml" => "yaml",
        "md" | "markdown" => "markdown",
        "html" | "htm" => "html",
        "css" | "scss" | "less" => "css",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "cc" | "cxx" | "hpp" | "hh" => "cpp",
        "cs" => "csharp",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "php" => "php",
        "rb" => "ruby",
        "swift" => "swift",
        "scala" => "scala",
        "lua" => "lua",
        "zig" => "zig",
        "ex" | "exs" => "elixir",
        "sh" | "bash" | "zsh" => "bash",
        "sql" => "sql",
        "proto" => "proto",
        "graphql" | "gql" => "graphql",
        "svelte" => "svelte",
        "astro" => "astro",
        "diff" | "patch" => "diff",
        _ => "text",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_is_the_same_from_wsl() {
        assert_eq!(on_this_device("/mnt/d/Work/app"), on_this_device("D:\\work\\app"));
        assert_eq!(on_this_device("/mnt/data/app"), "/mnt/data/app");
        assert_eq!(on_this_device("/home/me/app"), "/home/me/app");
    }

    #[test]
    fn takes_paths_of_both_systems_apart() {
        assert_eq!(join("C:\\a", "b"), "C:\\a\\b");
        assert_eq!(join("C:\\", "b"), "C:\\b");
        assert_eq!(join("/", "b"), "/b");
        assert_eq!(name("/home/me/"), "me");
        assert_eq!(name("/a\\b"), "a\\b");
        assert_eq!(name("C:\\a\\b.rs"), "b.rs");
        assert_eq!(name("/"), "/");
        assert_eq!(parent("/a/b"), Some("/a"));
        assert_eq!(parent("/a"), Some("/"));
        assert_eq!(parent("C:\\a"), Some("C:\\"));
        assert_eq!(parent("/"), None);
    }

    #[test]
    fn relates_paths() {
        assert_eq!(relative("/a", "/a/b/c"), Some("b/c"));
        assert_eq!(relative("/a", "/ab"), None);
        assert_eq!(relative("/", "/a"), Some("a"));
        assert!(same("C:/Users/Me", "c:\\users\\me\\"));
        assert!(!same("/a/B", "/a/b"));
    }

    #[test]
    fn resolves_what_programs_print() {
        assert_eq!(resolve("/p/src", "/home/me", "../a.rs"), "/p/a.rs");
        assert_eq!(resolve("/p", "/home/me", "~/a.rs"), "/home/me/a.rs");
        assert_eq!(resolve("C:\\p", "C:\\me", "src/a.rs"), "C:\\p\\src\\a.rs");
        assert_eq!(resolve("/p", "/home/me", "/x"), "/x");
    }

    #[test]
    fn finds_places() {
        let at = |line, column| Some(Place { line, column });
        assert_eq!(split_place("src/a.rs:12:5"), ("src/a.rs", at(11, 4)));
        assert_eq!(split_place("src/a.rs:12:"), ("src/a.rs", at(11, 0)));
        assert_eq!(split_place("C:\\a.rs:3"), ("C:\\a.rs", at(2, 0)));
        assert_eq!(split_place("a.cs(3,4)"), ("a.cs", at(2, 3)));
        assert_eq!(split_place("C:\\a.rs"), ("C:\\a.rs", None));
    }

    #[test]
    fn knows_languages() {
        assert_eq!(language("/a/Main.RS"), "rust");
        assert_eq!(language("Makefile"), "make");
        assert_eq!(language("LICENSE"), "text");
    }
}
