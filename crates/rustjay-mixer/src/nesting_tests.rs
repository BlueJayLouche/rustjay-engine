//! Nesting, and the solo scoping that goes with it.
//!
//! The property under test: work inside one group must not silence or disturb
//! what is outside it. That is what lets one deck be prepared while another is
//! live.

use super::tests::Stub;
use super::*;

/// A mixer with `n` channels named `c0..cn`, bottom of the stack first.
fn mixer_with(n: usize) -> Mixer {
    let mut m = Mixer::new();
    m.use_crossfader = false;
    for i in 0..n {
        m.add_channel(Channel::new(
            format!("c{i}"),
            format!("C{i}"),
            Box::new(Stub),
        ))
        .unwrap();
    }
    m
}

fn group(m: &mut Mixer, uuid: &str, members: &[&str]) {
    let members: Vec<String> = members.iter().map(|s| s.to_string()).collect();
    assert!(
        m.group_channels(uuid, uuid, &members).is_some(),
        "grouping {uuid} failed"
    );
}

#[test]
fn a_group_nests_inside_another() {
    let mut m = mixer_with(4);
    group(&mut m, "inner", &["c0", "c1"]);
    group(&mut m, "outer", &["c2", "c3"]);
    assert!(m.set_group_parent("inner", Some("outer")));

    assert_eq!(m.group_depth("outer"), Some(0));
    assert_eq!(m.group_depth("inner"), Some(1));
    // Deepest first, or a parent samples a child that has not rendered.
    assert_eq!(
        m.group_render_order().first().map(String::as_str),
        Some("inner")
    );
    // Only the outermost group reaches the master.
    assert_eq!(m.top_level_ancestor("inner"), "outer");
}

#[test]
fn a_group_cannot_become_its_own_ancestor() {
    let mut m = mixer_with(4);
    group(&mut m, "a", &["c0", "c1"]);
    group(&mut m, "b", &["c2", "c3"]);
    assert!(m.set_group_parent("b", Some("a")));
    // b is inside a, so a cannot go inside b.
    assert!(!m.set_group_parent("a", Some("b")));
    assert!(!m.set_group_parent("a", Some("a")));
    assert!(!m.set_group_parent("a", Some("nonexistent")));
    assert_eq!(m.group_depth("a"), Some(0));
}

#[test]
fn a_cycle_does_not_hang_the_render_thread() {
    let mut m = mixer_with(4);
    group(&mut m, "a", &["c0", "c1"]);
    group(&mut m, "b", &["c2", "c3"]);
    // Force a cycle past the guard, as a corrupt scene file could.
    m.groups[0].parent = Some("b".into());
    m.groups[1].parent = Some("a".into());
    assert_eq!(m.group_depth("a"), None, "a cycle must not report a depth");
    // Bounded walks, and the layers stay audible rather than vanishing.
    assert_eq!(m.group_render_order().len(), 2);
    assert!(m.group_audible("a"));
}

#[test]
fn the_group_cap_holds() {
    let mut m = mixer_with(16);
    for i in 0..MAX_GROUPS {
        let a = format!("c{}", i * 2);
        let b = format!("c{}", i * 2 + 1);
        assert!(
            m.group_channels(format!("g{i}"), "g", &[a, b]).is_some(),
            "group {i} should fit"
        );
    }
    assert!(
        m.group_channels("overflow", "g", &["c0".into(), "c1".into()])
            .is_none(),
        "a group past the cap is four more full-resolution textures"
    );
}

#[test]
fn solo_inside_one_group_leaves_the_other_alone() {
    let mut m = mixer_with(4);
    group(&mut m, "deck_a", &["c0", "c1"]);
    group(&mut m, "deck_b", &["c2", "c3"]);

    // Audition one layer on deck A.
    m.channels[0].solo = true;
    let eff = m.effective_opacities();

    assert!(eff[0] > 0.0, "the soloed layer plays");
    assert_eq!(eff[1], 0.0, "its sibling in deck A is silenced");
    assert!(
        eff[2] > 0.0 && eff[3] > 0.0,
        "deck B is untouched — soloing on the deck you are preparing must \
         not blank the deck that is on screen"
    );
}

#[test]
fn solo_on_a_top_level_group_silences_the_other_decks() {
    let mut m = mixer_with(5);
    group(&mut m, "deck_a", &["c0", "c1"]);
    group(&mut m, "deck_b", &["c2", "c3"]);
    m.groups
        .iter_mut()
        .find(|g| g.uuid == "deck_a")
        .unwrap()
        .solo = true;

    let eff = m.effective_opacities();
    let idx = |uuid: &str| m.channels.iter().position(|c| c.uuid == uuid).unwrap();
    assert!(eff[idx("c0")] > 0.0 && eff[idx("c1")] > 0.0, "deck A plays");
    assert_eq!(eff[idx("c2")], 0.0, "deck B is silenced");
    assert_eq!(eff[idx("c3")], 0.0, "deck B is silenced");
    assert_eq!(eff[idx("c4")], 0.0, "so is the ungrouped layer");
}

#[test]
fn muting_an_outer_group_silences_what_nests_inside_it() {
    let mut m = mixer_with(4);
    group(&mut m, "inner", &["c0", "c1"]);
    group(&mut m, "outer", &["c2", "c3"]);
    assert!(m.set_group_parent("inner", Some("outer")));
    m.groups
        .iter_mut()
        .find(|g| g.uuid == "outer")
        .unwrap()
        .mute = true;

    let eff = m.effective_opacities();
    let idx = |uuid: &str| m.channels.iter().position(|c| c.uuid == uuid).unwrap();
    assert_eq!(eff[idx("c0")], 0.0, "a nested member follows its ancestor");
    assert_eq!(eff[idx("c1")], 0.0);
}

#[test]
fn a_nested_group_composites_into_its_parent_not_the_master() {
    let mut m = mixer_with(4);
    group(&mut m, "inner", &["c0", "c1"]);
    group(&mut m, "outer", &["c2", "c3"]);
    assert!(m.set_group_parent("inner", Some("outer")));

    let items = m.group_items("outer");
    assert!(
        items.contains(&GroupItem::Group("inner".into())),
        "outer composites inner: {items:?}"
    );
    assert!(
        m.group_items("inner")
            .iter()
            .all(|i| matches!(i, GroupItem::Channel(_))),
        "inner holds only layers"
    );
    // Every layer, at any depth, resolves to the one group that reaches master.
    for c in &m.channels {
        assert_eq!(m.top_level_ancestor(c.group.as_deref().unwrap()), "outer");
    }
}
