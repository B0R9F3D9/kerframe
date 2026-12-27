#[derive(Clone, Debug)]
pub(super) struct Hit {
    pub score: i32,
    pub indices: Vec<usize>,
    pub alias: bool,
}

fn subsequence(query: &[char], label: &str) -> Option<Hit> {
    let chars: Vec<_> = label.chars().collect();
    if query.len() > chars.len() {
        return None;
    }
    let title = label
        .split_once(": ")
        .map_or(0, |(s, _)| s.chars().count() + 2);
    // Matching the namespace prefix outranks a title-only match (`setti` opens Settings).
    let namespace_prefix = title > 0
        && query.len() <= title - 2
        && chars
            .iter()
            .zip(query)
            .all(|(c, q)| c.to_lowercase().next() == Some(*q));
    let mut best = None;
    for start in 0..chars.len() {
        if chars[start].to_lowercase().next() != query.first().copied() {
            continue;
        }
        let mut indices = vec![start];
        let mut score = if namespace_prefix { 24 } else { 0 };
        let mut run = 0;
        let mut cursor = start;
        for (n, &q) in query.iter().enumerate() {
            let Some(pos) = chars[cursor..]
                .iter()
                .position(|c| c.to_lowercase().next() == Some(q))
            else {
                break;
            };
            cursor += pos;
            if n > 0 {
                indices.push(cursor);
            }
            if cursor == 0 || !chars[cursor - 1].is_alphanumeric() {
                score += 18;
            }
            run = if pos == 0 { run + 1 } else { 0 };
            score += 6 * run.min(6) - pos.min(12) as i32;
            cursor += 1;
        }
        if indices.len() != query.len() {
            continue;
        }
        if cursor - start == query.len() {
            score += 40;
            if start >= title {
                score += 30;
            }
            if start == title {
                score += 20;
            }
        }
        score -= chars.len().min(120) as i32 / 4;
        if best.as_ref().is_none_or(|h: &Hit| h.score < score) {
            best = Some(Hit {
                score,
                indices,
                alias: false,
            });
        }
    }
    best
}
pub(super) fn find(query: &str, label: &str, keywords: &str) -> Option<Hit> {
    let query: Vec<_> = query
        .trim()
        .chars()
        .filter_map(|c| c.to_lowercase().next())
        .collect();
    if query.is_empty() {
        return Some(Hit {
            score: 0,
            indices: vec![],
            alias: false,
        });
    }
    subsequence(&query, label).or_else(|| {
        subsequence(&query, keywords).map(|h| Hit {
            score: h.score - 40,
            indices: vec![],
            alias: true,
        })
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn highlights_and_ranking() {
        let hit = |q, l| find(q, l, "").map(|h| h.score);
        assert!(hit("cut", "edit: cut") > hit("cut", "edit: scuttle"));
        assert!(hit("cut", "edit: cut") > hit("cut", "edit: c u t"));
        assert_eq!(
            find("setti", "settings: open settings", "").map(|h| h.indices),
            Some((15..20).collect())
        );
        assert_eq!(find("Ёж", "🦊 ёЖ", "").map(|h| h.indices), Some(vec![2, 3]));
        assert!(find("ps12", "player: preview scale 1/2", "").is_some());
        assert!(
            find("razor", "edit: split", "razor").is_some_and(|h| h.indices.is_empty() && h.alias)
        );
    }
}
