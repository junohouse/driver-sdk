//! What every television and streaming driver here turned out to write for itself.
//!
//! Two things, each copied into `hisense`, `roku`, `vizio` and `samsung` before it landed here:
//! the connection ids a set's jacks are known by, and matching an app name the way somebody says
//! it against what the box reports as installed.
//!
//! # Connection ids
//!
//! A project remembers what an installer wired by connection id, so the id has to come from what
//! the jack *is* — never from where it happened to sit in a list a firmware update can reorder.
//! One scheme for every television means an HDMI 2 is 1002 whichever driver reported it:
//!
//! | jack                  | id          | class        |
//! | --------------------- | ----------- | ------------ |
//! | HDMI *n* (1–99)       | 1000 + *n*  | `HDMI`       |
//! | composite / AV        | 1101        | `COMPOSITE`  |
//! | component             | 1102        | `COMPONENT`  |
//! | antenna / tuner       | 1201        | `RF_UHF_VHF` |

use crate::LocalId;
use crate::host::{ConnectionDecl, Direction};

pub const COMPOSITE: LocalId = 1101;
pub const COMPONENT: LocalId = 1102;
pub const TUNER: LocalId = 1201;

/// HDMI *n*'s connection id, from the number as the set prints it — `"2"`, `" 2"`, `"02"`.
pub fn hdmi(n: &str) -> Option<LocalId> {
    n.trim()
        .parse::<LocalId>()
        .ok()
        .filter(|n| (1..=99).contains(n))
        .map(|n| 1000 + n)
}

/// The jack number an HDMI connection id stands for — the inverse of [`hdmi`].
pub fn hdmi_number(id: u64) -> Option<u64> {
    (1001..=1099).contains(&id).then(|| id - 1000)
}

/// The pathfinder's name for the cable a connection id takes.
pub fn signal_class(id: LocalId) -> &'static str {
    match id {
        COMPOSITE => "COMPOSITE",
        COMPONENT => "COMPONENT",
        TUNER => "RF_UHF_VHF",
        _ => "HDMI",
    }
}

/// One of a television's inputs: a consumer jack on the screen's proxy, classed by its id.
pub fn input(id: LocalId, proxy: LocalId, name: impl Into<String>) -> ConnectionDecl {
    ConnectionDecl {
        id,
        proxy: Some(proxy),
        dir: Direction::Consumer,
        class: signal_class(id).into(),
        name: name.into(),
    }
}

fn normalize(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// Which of `names` somebody meant: exact, then prefix, then substring, ignoring case, spaces
/// and punctuation — "netflix" is "Netflix", "prime" is "Prime Video", "disney" is "Disney+".
/// People do not say an app's full installed name. Returns the index of the best match; the
/// first wins a tie.
pub fn best_match<'a>(want: &str, names: impl IntoIterator<Item = &'a str>) -> Option<usize> {
    let want = normalize(want);
    if want.is_empty() {
        return None;
    }
    let mut best: Option<(u8, usize)> = None;
    for (i, name) in names.into_iter().enumerate() {
        let n = normalize(name);
        if n.is_empty() {
            continue;
        }
        let rank = if n == want {
            0
        } else if n.starts_with(&want) || want.starts_with(&n) {
            1
        } else if n.contains(&want) || want.contains(&n) {
            2
        } else {
            continue;
        };
        if best.is_none_or(|(r, _)| rank < r) {
            best = Some((rank, i));
        }
    }
    best.map(|(_, i)| i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_come_from_what_the_jack_is() {
        assert_eq!(hdmi("2"), Some(1002));
        assert_eq!(hdmi(" 4"), Some(1004), "spacing varies between models");
        assert_eq!(hdmi("0"), None);
        assert_eq!(hdmi("100"), None);
        assert_eq!(hdmi_number(1003), Some(3));
        assert_eq!(hdmi_number(TUNER as u64), None);
        assert_eq!(signal_class(1001), "HDMI");
        assert_eq!(signal_class(TUNER), "RF_UHF_VHF");
        let c = input(COMPOSITE, 2, "AV");
        assert_eq!(
            (c.class.as_str(), c.proxy, c.dir),
            ("COMPOSITE", Some(2), Direction::Consumer)
        );
    }

    #[test]
    fn app_names_match_the_way_people_say_them() {
        let names = ["Netflix", "Prime Video", "Disney+", "The Roku Channel"];
        assert_eq!(best_match("netflix", names), Some(0));
        assert_eq!(best_match("prime", names), Some(1));
        assert_eq!(
            best_match("Disney Plus", names),
            Some(2),
            "said longer than the name"
        );
        assert_eq!(best_match("disney", names), Some(2));
        assert_eq!(best_match("hbo", names), None);
        assert_eq!(best_match("", names), None, "nothing said matches nothing");
        assert_eq!(
            best_match("youtube", ["", "YouTube"]),
            Some(1),
            "an unnamed entry is not a wildcard"
        );
    }
}
