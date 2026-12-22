use live_reflex::{
    play::{Play, Sight},
    Frame,
};
use serde_json::{json, Value};
use voice_protocol::live::{Button, Point, Step};

fn plan() -> Value {
    let mut plan = json!({});
    for (name, action) in [
        ("burning", "pour"),
        ("lava", "stop"),
        ("falling", "jump"),
        ("water", "swim"),
        ("monster", "flee"),
        ("cave", "search"),
        ("tree", "harvest"),
        ("walking", "advance"),
    ] {
        plan[name] = json!({"question":format!("Is {name} visible?"),"action":action});
    }
    plan
}
fn game() -> Play {
    Play::parse(&plan().to_string(), true).unwrap()
}
fn frame(now: u64) -> Frame {
    Frame::new(now, now, 8, 4, vec![0; 128].into()).unwrap()
}
fn released(step: Option<Step>) -> bool {
    matches!(step,Some(Step::Hold{keys,buttons,look:None,..}) if keys.is_empty()&&buttons.is_empty())
}

#[test]
fn validate_all_sheets_before_play() {
    let mut p = plan();
    p["walking"]["command"] = json!("open");
    assert!(Play::parse(&p.to_string(), true).is_err());
    p = plan();
    p["monster"]["action"] = json!("escape");
    assert!(Play::parse(&p.to_string(), true).is_err());
    let mut g = game();
    assert_eq!(g.questions()[0], "Is burning visible?");
    assert!(g.answer(0, &[f32::NAN; 8]).is_err());
    assert!(g.answer(1, &[0.0; 7]).is_err());
}

#[test]
fn plan_only_on_unknown_and_never_renew_stale_advice() {
    let mut g = game();
    let s = Sight::default();
    let mut p = [0.; 8];
    g.answer(0, &p).unwrap();
    let unknown = g.decide(&frame(0), 0, s);
    assert!(unknown.refresh && released(unknown.step));
    assert!(!g.decide(&frame(1), 1, s).refresh);
    p[7] = 0.95;
    g.answer(10, &p).unwrap();
    assert!(g.answer(8, &p).is_err());
    let action = g.decide(&frame(20), 20, s);
    assert!(!action.refresh);
    assert!(matches!(action.step,Some(Step::Hold{keys,..}) if keys==["w"]));
    assert!(released(g.decide(&frame(360_000_000), 360_000_000, s).step));
    assert!(released(g.decide(&frame(11), 140_000_000, s).step));
}

#[test]
fn priority_and_relative_aim_follow_the_picture() {
    let mut g = game();
    let s = Sight {
        target: Some(Point { x: 2., y: 2. }),
        blocked: false,
        hazard: false,
        in_reach: false,
    };
    let mut p = [0.; 8];
    p[6] = 0.93;
    p[7] = 0.98;
    g.answer(10, &p).unwrap();
    assert_eq!(g.situation(), Some("tree"));
    assert!(
        matches!(g.decide(&frame(10),10,s).step,Some(Step::Hold{look:Some(point),..}) if point.x<0.)
    );
    p[1] = 0.95;
    g.answer(20, &p).unwrap();
    assert!(released(g.decide(&frame(20), 20, s).step));
    p[0] = 0.91;
    g.answer(30, &p).unwrap();
    assert_eq!(g.situation(), Some("burning"));
    assert!(
        matches!(g.decide(&frame(30),30,s).step,Some(Step::Hold{look:Some(point),..}) if point.y>0.)
    );
    g.answer(300_000_000, &p).unwrap();
    assert!(
        matches!(g.decide(&frame(400_000_000),400_000_000,s).step,Some(Step::Hold{buttons,..}) if buttons==[Button::Right])
    );
}

#[test]
fn track_a_moving_target_and_reject_lost_evidence() {
    use live_reflex::play::{aim, track};
    let scene = |t, left: usize| {
        let mut pixels = vec![0; 64 * 32 * 4];
        for y in 12..21 {
            for x in left..left + 9 {
                let v = (13 * x.wrapping_sub(left) + 71 * y) as u8;
                let i = (64 * y + x) * 4;
                pixels[i..i + 3].fill(v);
            }
        }
        Frame::new(t, t, 64, 32, pixels.into()).unwrap()
    };
    let a = scene(0, 40);
    let b = scene(50_000_000, 28);
    let from = Point { x: 44., y: 16. };
    let predicted = Point { x: 35., y: 16. };
    let here = track(&a, &b, from, predicted).unwrap();
    assert_eq!(here.x, 32.);
    assert_eq!(here.y, 16.);
    assert!(aim(&a, from).unwrap().look.unwrap().x > 0.);
    let on = aim(&b, here).unwrap();
    assert!(on.centered && on.ahead && on.look.is_none());
    assert!(track(&b, &a, here, from).is_none());
    assert!(track(&a, &scene(150_000_000, 28), from, predicted).is_none());
    assert!(track(&a, &b, Point { x: 8., y: 16. }, predicted).is_none());
    assert!(track(&a, &b, from, Point { x: f32::NAN, y: 0. }).is_none());
    assert!(aim(&a, Point { x: 64., y: 0. }).is_none());
}

#[test]
fn learn_colors_from_an_example_without_learning_the_background() {
    use live_reflex::play::Palette;
    let mut pixels = vec![0; 128];
    for pixel in pixels.chunks_exact_mut(4).take(4) {
        pixel.copy_from_slice(&[30, 75, 135, 255]);
    }
    let source = Frame::new(1, 1, 8, 4, pixels.into()).unwrap();
    let patch = [0, 0, 500, 250];
    let palette = Palette::learn(&source, patch).unwrap();
    assert_eq!(palette.coverage(&source, patch), Some(1000));
    assert_eq!(palette.coverage(&source, [0, 0, 1000, 1000]), Some(125));
    assert_eq!(palette.coverage(&frame(2), patch), Some(0));
    assert_eq!(palette.coverage(&source, [0, 0, 0, 1000]), None);
    assert!(Palette::learn(&frame(1), patch).is_none());
    assert!(Palette::learn(&source, [0, 0, 1001, 250]).is_none());
}

#[test]
fn do_not_repeat_mouse_motion_or_reactivate_rejected_evidence() {
    let mut g = game();
    let mut p = [0.; 8];
    p[0] = 0.9;
    let s = Sight::default();
    g.answer(100, &p).unwrap();
    assert!(!released(g.decide(&frame(100), 100, s).step));
    assert!(released(g.decide(&frame(100), 110, s).step));
    assert!(released(g.decide(&frame(99), 111, s).step));
    assert!(released(
        g.decide(&frame(120), 120, Sight { hazard: true, ..s }).step
    ));
    assert!(g.answer(130, &[0.; 7]).is_err());
    assert!(g.answer(125, &p).is_err());
    assert!(released(g.decide(&frame(140), 140, s).step));
}

#[test]
fn a_tracked_tree_never_authorizes_harvest_during_travel() {
    let mut p = [0.; 8];
    p[6] = 0.95;
    let s = Sight {
        target: Some(Point { x: 4., y: 2. }),
        in_reach: true,
        ..Sight::default()
    };
    let mut travel = Play::parse(&plan().to_string(), false).unwrap();
    let mut harvest = game();
    for g in [&mut travel, &mut harvest] {
        g.answer(10, &p).unwrap();
    }
    assert!(
        matches!(travel.decide(&frame(20),20,s).step,Some(Step::Hold{buttons,..}) if buttons.is_empty())
    );
    assert!(
        matches!(harvest.decide(&frame(20),20,s).step,Some(Step::Hold{keys,buttons,..}) if keys.is_empty() && buttons==[Button::Left])
    );
}

#[test]
fn the_example_fits_one_d1_request() {
    let p = Play::parse(include_str!("../examples/travel.json"), true).unwrap();
    assert_eq!(p.questions().len(), 8);
    assert_eq!(p.questions()[6], "Is a tree trunk visible?");
}

#[test]
fn rejects_bad_frames_and_model_answers() {
    assert!(Frame::new(0, 0, u32::MAX, u32::MAX, [].into()).is_err());
    assert!(Frame::new(0, 0, 1, 1, [0; 3].into()).is_err());
    assert_eq!(
        live_reflex::model::answers(
            &json!({"answers":{"q1":{"probability":0.4},"q0":{"noul":0.7}}}),
            2
        )
        .unwrap(),
        [0.7, 0.4]
    );
    assert!(live_reflex::model::answers(&json!({"answers":{"q0":{"noul":2.}}}), 1).is_err());
}
