//! Compact state differences for delta-first observations.

use crate::project::Project;

/// `+id` added, `-id` removed, `~id` changed. Groups: assets, clips, annotations, values,
/// effect definitions (`effect:name`), plus `timeline` and `settings` markers.
pub fn diff(old: &Project, new: &Project) -> Vec<String> {
    let mut out = Vec::new();
    keyed(&old.assets, &new.assets, "", &mut out);
    keyed(&old.clips, &new.clips, "", &mut out);
    keyed(&old.annotations, &new.annotations, "", &mut out);
    keyed(&old.titles, &new.titles, "", &mut out);
    keyed(&old.sequences, &new.sequences, "", &mut out);
    keyed(&old.values, &new.values, "$", &mut out);
    keyed(&old.effects, &new.effects, "effect:", &mut out);
    match (&old.subtitles, &new.subtitles) {
        (None, Some(_)) => out.push("+subtitles".into()),
        (Some(_), None) => out.push("-subtitles".into()),
        (Some(a), Some(b)) if a != b => out.push("~subtitles".into()),
        _ => {}
    }
    if old.markers != new.markers {
        out.push("~markers".into());
    }
    if old.settings != new.settings {
        out.push("~settings".into());
    }
    if old.timeline != new.timeline {
        out.push("~timeline".into());
    }
    if old.name != new.name {
        out.push("~name".into());
    }
    out
}

fn keyed<V: PartialEq>(
    old: &std::collections::BTreeMap<String, V>,
    new: &std::collections::BTreeMap<String, V>,
    prefix: &str,
    out: &mut Vec<String>,
) {
    for (k, v) in new {
        match old.get(k) {
            None => out.push(format!("+{prefix}{k}")),
            Some(o) if o != v => out.push(format!("~{prefix}{k}")),
            _ => {}
        }
    }
    for k in old.keys() {
        if !new.contains_key(k) {
            out.push(format!("-{prefix}{k}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{Clip, Item, Scalar};
    use crate::time::Time;

    #[test]
    fn reports_added_changed_removed() {
        let mut a = Project::new("d");
        a.clips.insert(
            "keep".into(),
            Clip::new("keep", "x", Time::ZERO, Time::from_secs(1)),
        );
        a.clips.insert(
            "gone".into(),
            Clip::new("gone", "x", Time::ZERO, Time::from_secs(1)),
        );
        let mut b = a.clone();
        b.clips.remove("gone");
        b.clips.get_mut("keep").unwrap().src_out = Time::from_secs(2);
        b.clips.insert(
            "new".into(),
            Clip::new("new", "x", Time::ZERO, Time::from_secs(1)),
        );
        b.values.insert("t".into(), Scalar::Number(1.0));
        b.main_track_mut()
            .items
            .push(Item::Clip { clip: "new".into() });
        assert_eq!(
            diff(&a, &b),
            vec!["~keep", "+new", "-gone", "+$t", "~timeline"]
        );
        assert!(diff(&a, &a).is_empty());
        let def = crate::effect::EffectDef::new("effect vf() { picture }");
        b.effects.insert("vf".into(), def);
        assert_eq!(
            diff(&a, &b),
            vec!["~keep", "+new", "-gone", "+$t", "+effect:vf", "~timeline"]
        );
    }
}
