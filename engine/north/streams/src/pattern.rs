//! Select patterns (RFC 0006 §3): `Channel/Device/Tag` paths with `*` (within one level), `**` (a whole level that
//! stands for any number of levels, including none) and `?` (one character). Matching is case-sensitive, as names
//! are. The prefixes `group:`, `device:` and `event:` are handled by [`Pattern`].

/// Does `text` match the level pattern `pat` (`*` any run of characters, `?` one character)?
fn glob_level(pat: &[char], text: &[char]) -> bool {
    // iterative two-pointer match with backtracking to the last `*`: linear in practice, no recursion
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut mark) = (None::<usize>, 0usize);
    while t < text.len() {
        if p < pat.len() && (pat[p] == '?' || (pat[p] != '*' && pat[p] == text[t])) {
            p += 1;
            t += 1;
        } else if p < pat.len() && pat[p] == '*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(s) = star {
            p = s + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pat.len() && pat[p] == '*' {
        p += 1;
    }
    p == pat.len()
}

/// Match levels: `**` takes any number of levels (zero too).
fn match_levels(pat: &[Vec<char>], path: &[Vec<char>]) -> bool {
    // dynamic programming over (pattern level, path level); sizes are tiny (a path has 3 or 4 levels)
    let (np, nt) = (pat.len(), path.len());
    let mut ok = vec![vec![false; nt + 1]; np + 1];
    ok[np][nt] = true;
    for i in (0..np).rev() {
        let double = pat[i] == ['*', '*'];
        for j in (0..=nt).rev() {
            ok[i][j] = if double {
                ok[i + 1][j] || (j < nt && ok[i][j + 1])
            } else {
                j < nt && glob_level(&pat[i], &path[j]) && ok[i + 1][j + 1]
            };
        }
    }
    ok[0][0]
}

fn levels(s: &str) -> Vec<Vec<char>> {
    s.split('/').map(|l| l.chars().collect()).collect()
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// A tag path pattern.
    Tag,
    /// `device:<pattern over Channel/Device>`: every tag of the matching devices.
    Device,
    /// `group:<pattern over Channel/Device/Group>`: the tags whose name starts with `Group.`.
    Group,
    /// `event:<name>`: not a tag; selects an event.
    Event(String),
}

/// One compiled select pattern.
#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    kind: Kind,
    levels: Vec<Vec<char>>,
    /// A level starts with a literal `_`: the pattern asks for system tags by name.
    names_system: bool,
}

impl Pattern {
    /// Compile one pattern. The syntax rules are the ones `config::streams` checks at load; this only fails on a
    /// pattern the loader would have refused.
    pub fn new(src: &str) -> Result<Pattern, String> {
        if let Some(name) = src.strip_prefix("event:") {
            return Ok(Pattern { kind: Kind::Event(name.to_string()), levels: vec![], names_system: false });
        }
        let (kind, body) = if let Some(b) = src.strip_prefix("group:") {
            (Kind::Group, b)
        } else if let Some(b) = src.strip_prefix("device:") {
            (Kind::Device, b)
        } else {
            (Kind::Tag, src)
        };
        if body.is_empty() || body.split('/').any(str::is_empty) {
            return Err(format!("pattern {src:?} has an empty level"));
        }
        let levels = levels(body);
        // some level starts with a literal `_` (`…/_System.*`, `_System/_North/**`, `group:…/_System`)
        let names_system = levels.iter().any(|l| l.first() == Some(&'_'));
        Ok(Pattern { kind, levels, names_system })
    }

    pub fn is_event(&self) -> bool {
        matches!(self.kind, Kind::Event(_))
    }

    pub fn event_name(&self) -> Option<&str> {
        match &self.kind {
            Kind::Event(n) => Some(n),
            _ => None,
        }
    }

    /// Does the pattern select the tag `path` (`Channel/Device/Tag`), whose device is `device` (`Channel/Device`)
    /// and whose name is `tag`? System tags are only matched by a pattern that names them (`…/_System.*`).
    pub fn matches_tag(&self, device: &str, tag: &str, system: bool) -> bool {
        match &self.kind {
            Kind::Event(_) => false,
            Kind::Device => (!system || self.names_system) && match_levels(&self.levels, &levels(device)),
            Kind::Group => {
                if system && !self.names_system {
                    return false;
                }
                // every proper dotted prefix of the tag name is a group: A.B.T is in groups A and A.B
                let mut groups = tag.match_indices('.').map(|(i, _)| &tag[..i]);
                groups.any(|g| match_levels(&self.levels, &levels(&format!("{device}/{g}"))))
            }
            Kind::Tag => {
                if system && !self.names_system {
                    return false;
                }
                match_levels(&self.levels, &levels(&format!("{device}/{tag}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(pat: &str, device: &str, tag: &str) -> bool {
        Pattern::new(pat).unwrap().matches_tag(device, tag, false)
    }

    #[test]
    fn wildcards() {
        assert!(m("Plant A/PLC1/FLOW_1", "Plant A/PLC1", "FLOW_1"));
        assert!(!m("Plant A/PLC1/FLOW_1", "Plant A/PLC1", "FLOW_2"));
        assert!(m("Plant A/PLC1/FLOW_*", "Plant A/PLC1", "FLOW_17"));
        assert!(m("Plant A/PLC1/FLOW_*", "Plant A/PLC1", "FLOW_"));
        assert!(!m("Plant A/PLC1/FLOW_*", "Plant A/PLC1", "XFLOW_1"));
        assert!(m("Plant A/PLC1/?LOW_1", "Plant A/PLC1", "FLOW_1"));
        assert!(!m("Plant A/PLC1/?LOW_1", "Plant A/PLC1", "LOW_1"));
        assert!(m("*/PLC1/*", "Plant A/PLC1", "T"));
        assert!(!m("*/PLC1/*", "Plant A/B/PLC1", "T"), "* stays within one level");
        assert!(m("a*c*e/x/y", "abcde/x", "y"));
        assert!(m("*a*a*a*/x/y", "aaaa/x", "y"));
        assert!(!m("*a*a*a*/x/y", "aa/x", "y"));
    }

    #[test]
    fn double_star_is_any_number_of_levels() {
        assert!(m("Plant A/**", "Plant A/PLC1", "T"));
        assert!(m("Plant A/**", "Plant A/PLC1", "G.T"));
        assert!(m("**", "Plant A/PLC1", "T"));
        assert!(m("**/T", "Plant A/PLC1", "T"));
        assert!(m("Plant A/**/T", "Plant A/PLC1", "T"));
        assert!(!m("Plant B/**", "Plant A/PLC1", "T"));
        assert!(!m("Plant A/**/X", "Plant A/PLC1", "T"));
        assert!(m("**/_Debug*", "P/D", "_Debug1"));
    }

    #[test]
    fn case_is_significant_and_unicode_works() {
        assert!(!m("plant a/**", "Plant A/PLC1", "T"));
        assert!(m("Zürich/**", "Zürich/SPS", "Druck"));
        assert!(m("Z?rich/**", "Zürich/SPS", "Druck"));
    }

    #[test]
    fn device_and_group_prefixes() {
        assert!(m("device:Plant A/PLC1", "Plant A/PLC1", "anything"));
        let sys = |p: &str| Pattern::new(p).unwrap().matches_tag("Plant A/PLC1", "_System.Status", true);
        assert!(!sys("device:Plant A/PLC1"), "a device selects its tags, not its system tags (system: true does)");
        assert!(sys("group:Plant A/PLC1/_System"));
        assert!(m("device:Plant A/*", "Plant A/PLC2", "x"));
        assert!(!m("device:Plant A/PLC1", "Plant A/PLC2", "x"));
        assert!(m("group:Plant A/PLC1/Pumps", "Plant A/PLC1", "Pumps.P1"));
        assert!(m("group:Plant A/PLC1/Pumps", "Plant A/PLC1", "Pumps.North.P1"));
        assert!(m("group:Plant A/PLC1/Pumps.North", "Plant A/PLC1", "Pumps.North.P1"));
        assert!(!m("group:Plant A/PLC1/Pumps", "Plant A/PLC1", "Pump1"));
        assert!(!m("group:Plant A/PLC1/Pumps", "Plant A/PLC1", "Pumps"), "a tag named like the group is not in it");
        assert!(m("group:**/Pumps", "Plant A/PLC1", "Pumps.P1"));
    }

    #[test]
    fn system_tags_need_a_pattern_that_names_them() {
        let sys = |pat: &str| Pattern::new(pat).unwrap().matches_tag("Plant A/PLC1", "_System.Status", true);
        assert!(!sys("Plant A/**"));
        assert!(!sys("**"));
        assert!(!sys("Plant A/PLC1/*"));
        assert!(sys("Plant A/PLC1/_System.*"));
        assert!(sys("Plant A/PLC1/_*"));
        assert!(sys("Plant A/**/_System.Status"));
    }

    #[test]
    fn events_are_not_tags() {
        let p = Pattern::new("event:device_status_changed").unwrap();
        assert!(p.is_event() && p.event_name() == Some("device_status_changed"));
        assert!(!p.matches_tag("a/b", "c", false));
    }

    #[test]
    fn bad_patterns_are_refused() {
        for bad in ["", "a//b", "/a", "a/", "group:", "device:/x"] {
            assert!(Pattern::new(bad).is_err(), "{bad:?}");
        }
    }
}
