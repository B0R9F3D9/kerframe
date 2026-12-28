use std::path::Path;

pub(super) fn detail(path: &Path) -> String {
    #[cfg(windows)]
    let value = path.to_string_lossy().into_owned();
    #[cfg(not(windows))]
    let value = std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .and_then(|home| path.strip_prefix(home).ok())
        .map_or_else(
            || path.to_string_lossy().into_owned(),
            |tail| Path::new("~").join(tail).to_string_lossy().into_owned(),
        );
    shorten(&value, std::path::MAIN_SEPARATOR, 42)
}

fn shorten(input: &str, sep: char, budget: usize) -> String {
    let normalized;
    let value = if sep == '\\' {
        normalized = input.strip_prefix(r"\\?\UNC\").map_or_else(
            || {
                input
                    .strip_prefix(r"\\?\")
                    .unwrap_or(input)
                    .replace('/', r"\")
            },
            |tail| format!(r"\\{}", tail.replace('/', r"\")),
        );
        normalized.as_str()
    } else {
        input
    };
    let trimmed = value.trim_end_matches(sep);
    if trimmed.is_empty() || (sep == '\\' && trimmed.ends_with(':') && trimmed.len() == 2) {
        return value.to_owned();
    }
    let value = trimmed;
    if value.chars().count() <= budget {
        return value.to_owned();
    }
    let mut parts = value.rsplit(sep);
    let name = parts.next().unwrap_or_default();
    if let Some(parent) = parts.next().filter(|s| !s.is_empty()) {
        let root = if sep == '\\' && value.starts_with(r"\\") {
            value.split(sep).take(4).collect::<Vec<_>>().join(r"\")
        } else {
            value.split(sep).next().unwrap_or_default().to_owned()
        };
        if value
            .strip_prefix(&root)
            .is_some_and(|tail| tail.split(sep).filter(|p| !p.is_empty()).nth(2).is_some())
        {
            let candidate = format!("{root}{sep}…{sep}{parent}{sep}{name}");
            if candidate.chars().count() <= budget {
                return candidate;
            }
        }
        if name.chars().count() + 2 <= budget {
            return format!("…{sep}{name}");
        }
    }
    shorten_file(name, budget)
}

fn shorten_file(name: &str, budget: usize) -> String {
    if name.chars().count() <= budget {
        return name.to_owned();
    }
    let (stem, ext) = name
        .rfind('.')
        .filter(|&i| i > 0 && name[i..].chars().count() + 3 <= budget)
        .map_or((name, ""), |i| name.split_at(i));
    let keep = budget.saturating_sub(1 + ext.chars().count());
    let prefix: String = stem.chars().take(keep.div_ceil(2)).collect();
    let suffix: String = stem
        .chars()
        .skip(stem.chars().count().saturating_sub(keep / 2))
        .collect();
    format!("{prefix}…{suffix}{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roots_extensions_and_unicode() {
        assert_eq!(shorten("foo/bar.mp4", '/', 10), "…/bar.mp4");
        assert_eq!(
            shorten("~/Movies/very_long_name.mp4", '/', 26),
            "…/very_long_name.mp4"
        );
        assert_eq!(shorten("~/Movies/Project/", '/', 42), "~/Movies/Project");
        assert_eq!(shorten("/", '/', 42), "/");
        assert_eq!(shorten(r"C:\", '\\', 42), r"C:\");
        assert_eq!(
            shorten(r"\\?\UNC\host/share/folder/file.mp4", '\\', 42),
            r"\\host\share\folder\file.mp4"
        );
        assert_eq!(
            shorten("~/Movies/clients/archive/ClientA/final.mp4", '/', 28),
            "~/…/ClientA/final.mp4"
        );
        assert_eq!(
            shorten(r"\\?\C:\Users\client\Videos\A\final.mp4", '\\', 23),
            r"C:\…\A\final.mp4"
        );
        assert_eq!(
            shorten(r"\\?\UNC\host\share\some\long\folder\A\final.mp4", '\\', 30),
            r"\\host\share\…\A\final.mp4"
        );
        assert_eq!(
            shorten("/longpath/verylongparent/file.mp4", '/', 12),
            "…/file.mp4"
        );
        let s = shorten("/очень/длинное/видео_🎬_монтаж_2026_финал.mp4", '/', 17);
        assert!(s.starts_with("видео") && s.ends_with("финал.mp4") && s.chars().count() == 17);
    }
}
