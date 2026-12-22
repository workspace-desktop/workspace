use super::*;

fn senses(mood: Mood) -> Senses {
    Senses {
        mood,
        voice: 0.,
        look: None,
        pointer: None,
        moved: [0.; 2],
        understood: 0,
        calm: false,
    }
}

const MS: Duration = Duration::from_millis(1);

/// Largest distance any corner of the three solid parts covers.
fn gap(a: Pose, b: Pose) -> f32 {
    let (a, b) = (a.matrices(), b.matrices());
    let mut far = 0f32;
    for i in [2, 3, 6] {
        for (x, y) in [(-1., -1.), (1., -1.), (1., 1.), (-1., 1.)] {
            let p = Vector4::new(x, y, 0., 1.);
            far = far.max((a[i] * p - b[i] * p).magnitude());
        }
    }
    far
}

fn run(m: &mut Motion, from: &mut Instant, ms: u64, sense: Senses) -> (usize, f32) {
    let (mut frames, mut far) = (0, 0f32);
    for _ in 0..ms {
        *from += MS;
        let old = m.pose;
        m.update(*from, sense);
        if m.pose != old {
            frames += 1;
            far = far.max(gap(m.pose, old));
        }
    }
    (frames, far)
}

#[test]
fn it_moves_again_when_reduced_motion_ends() {
    for mood in [Mood::Think, Mood::Work] {
        let mut now = Instant::now();
        let mut m = Motion::new(now, 7);
        let still = Senses {
            calm: true,
            ..senses(mood)
        };
        run(&mut m, &mut now, 300, still);
        assert_eq!(m.next, None);
        let (frames, _) = run(&mut m, &mut now, 300, senses(mood));
        assert!(frames > 5, "{mood:?} {frames}");
    }
}

#[test]
fn every_state_joins_every_other_without_a_jump() {
    use Mood::*;
    let moods = [
        Sleep, Idle, Listen, Think, Work, Speak, Wait, Done, Stop, Fail,
    ];
    for a in moods {
        for b in moods {
            // Also leave a state long before its movement has finished.
            for stay in [70, 130, 900] {
                let mut now = Instant::now();
                let mut m = Motion::new(now, 7);
                for mood in [Listen, a, b, a] {
                    let mut sense = senses(mood);
                    sense.voice = 0.8;
                    let (_, far) = run(&mut m, &mut now, stay, sense);
                    // One frame of unfolding swings a shell this far by itself.
                    assert!(far < 0.36, "{a:?} to {b:?} after {stay} ms moved {far}");
                }
                assert!(m.pose.0.iter().all(|n| n.s.x >= 0. && n.q.s.is_finite()));
            }
        }
    }
}

#[test]
fn the_first_frame_of_a_new_state_continues_the_old_movement() {
    for (a, b) in [
        (Mood::Work, Mood::Done),
        (Mood::Think, Mood::Fail),
        (Mood::Listen, Mood::Sleep),
    ] {
        let mut now = Instant::now();
        let mut m = Motion::new(now, 1);
        run(&mut m, &mut now, 1330, senses(a));
        let before = m.pose;
        m.update(now + MS, senses(b));
        // Shaking its head starts with a push, so that one may move more.
        let most = if b == Mood::Fail { 0.15 } else { 0.04 };
        assert!(gap(before, m.pose) < most, "{a:?} to {b:?}");
    }
}

#[test]
fn slow_and_fast_screens_agree() {
    let start = Instant::now();
    let mut poses = vec![];
    for step in [1u32, 4, 23] {
        let mut m = Motion::new(start, 3);
        m.update(start, senses(Mood::Idle));
        for i in 1..=(460 / step) {
            m.update(start + i * step * MS, senses(Mood::Idle));
            if i * step == 92 {
                m.poke(start + 92 * MS);
            }
        }
        poses.push(m.pose);
    }
    assert!(
        gap(poses[0], poses[1]) < 0.08,
        "{}",
        gap(poses[0], poses[1])
    );
    assert!(
        gap(poses[0], poses[2]) < 0.09,
        "{}",
        gap(poses[0], poses[2])
    );
}

#[test]
fn the_same_seed_repeats_and_gestures_come_at_uneven_times() {
    let start = Instant::now();
    let mut last = None;
    for _ in 0..2 {
        let mut now = start;
        let mut m = Motion::new(now, 99);
        run(&mut m, &mut now, 3000, senses(Mood::Idle));
        let (mut begins, mut moved) = (vec![], now);
        for _ in 0..240_000 {
            now += MS;
            let old = m.pose;
            m.update(now, senses(Mood::Idle));
            if m.pose != old {
                if now > moved + Duration::from_secs(2) {
                    begins.push(now - start);
                }
                moved = now;
            }
        }
        assert!((8..40).contains(&begins.len()), "{}", begins.len());
        let gaps: Vec<_> = begins.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.iter().max().unwrap() > &(*gaps.iter().min().unwrap() * 2));
        if let Some((old, pose)) = last.replace((begins.clone(), m.pose)) {
            assert_eq!((old, pose), (begins, m.pose));
        }
    }
}

#[test]
fn idle_rests_between_gestures() {
    let mut now = Instant::now();
    let mut m = Motion::new(now, 5);
    run(&mut m, &mut now, 2500, senses(Mood::Idle));
    let next = m.next.expect("a gesture is planned");
    assert!(next > now + Duration::from_secs(2));
    // The pointer, other damage and a busy desktop change nothing.
    let quiet = (next - now).as_millis() as u64 - 5;
    let mut sense = senses(Mood::Idle);
    sense.pointer = Some([0.3, 0.4]);
    assert_eq!(run(&mut m, &mut now, quiet, sense).0, 0);
    // A minute holds only a few seconds of small frames.
    let (frames, _) = run(&mut m, &mut now, 60_000, sense);
    assert!((10..900).contains(&frames), "{frames}");
    // Left alone, it moves about once in 40 seconds.
    let (frames, _) = run(&mut m, &mut now, 600_000, sense);
    assert!((100..1600).contains(&frames), "{frames}");
}

#[test]
fn asleep_and_still_moods_need_no_frames() {
    for calm in [false, true] {
        let mut now = Instant::now();
        let mut m = Motion::new(now, 5);
        assert!(m.asleep());
        let sense = |mood| Senses {
            calm,
            ..senses(mood)
        };
        run(&mut m, &mut now, 900, sense(Mood::Listen));
        assert!(!m.asleep());
        run(&mut m, &mut now, 2500, sense(Mood::Sleep));
        assert!(m.asleep() && m.next.is_none());
        assert_eq!(m.pose, Clip::Fold.sample(1.));
    }
}

#[test]
fn the_light_follows_the_voice() {
    for calm in [false, true] {
        let mut now = Instant::now();
        let mut m = Motion::new(now, 5);
        let mut sense = senses(Mood::Listen);
        sense.calm = calm;
        run(&mut m, &mut now, 1500, sense);
        let quiet = m.pose.0[LIGHT].s.y;
        assert!((0.2..0.3).contains(&quiet));
        assert_eq!(m.next, None, "a silent room needs no frames");
        sense.voice = 0.9;
        run(&mut m, &mut now, 100, sense);
        let rising = m.pose.0[LIGHT].s.y;
        run(&mut m, &mut now, 500, sense);
        let loud = m.pose.0[LIGHT].s.y;
        assert!(
            quiet + 0.2 < rising && rising < loud && loud > 0.88,
            "{rising} {loud}"
        );
        sense.voice = 0.;
        run(&mut m, &mut now, 200, sense);
        assert!(
            m.pose.0[LIGHT].s.y > quiet + 0.2,
            "it falls slower than it rises"
        );
    }
}

#[test]
fn pokes_hop_and_the_third_one_spins() {
    let mut now = Instant::now();
    let mut m = Motion::new(now, 5);
    run(&mut m, &mut now, 2500, senses(Mood::Idle));
    for n in 1..=3 {
        let before = m.pose;
        m.poke(now);
        let (frames, far) = run(&mut m, &mut now, 200, senses(Mood::Idle));
        assert!(frames > 8 && far < 0.5, "{frames} {far}");
        assert!(gap(before, m.pose) > 0.01);
        assert_eq!(m.spin.at.abs() > 20., n == 3);
    }
    run(&mut m, &mut now, 2500, senses(Mood::Idle));
    assert_eq!(m.pose, Clip::Idle.sample(0.));
}

#[test]
fn it_looks_leans_nods_and_shakes() {
    let mut now = Instant::now();
    let mut m = Motion::new(now, 5);
    run(&mut m, &mut now, 2000, senses(Mood::Idle));
    let mut sense = senses(Mood::Idle);
    sense.look = Some([1., 0.]);
    run(&mut m, &mut now, 900, sense);
    // Its right side turns away, so the front points to the right.
    let front = |p: Pose| (p.matrices()[0] * Vector4::new(0., 0., 1., 0.)).x;
    assert!(front(m.pose) > front(Clip::Idle.sample(0.)) + 0.4);
    run(&mut m, &mut now, 1500, senses(Mood::Idle));

    sense = senses(Mood::Idle);
    sense.moved = [0.3, 0.];
    now += 20 * MS;
    m.update(now, sense);
    run(&mut m, &mut now, 60, senses(Mood::Idle));
    assert!(m.sway[2].at.abs() > 1., "it leans when it is carried");

    run(&mut m, &mut now, 2500, senses(Mood::Idle));
    sense = senses(Mood::Think);
    sense.understood = 1;
    run(&mut m, &mut now, 70, sense);
    assert!(m.sway[0].at > 2., "it nods when it understood");
    run(&mut m, &mut now, 2500, sense);
    sense.mood = Mood::Fail;
    let (mut left, mut right) = (0f32, 0f32);
    for _ in 0..700 {
        run(&mut m, &mut now, 1, sense);
        left = left.min(m.sway[1].at);
        right = right.max(m.sway[1].at);
    }
    assert!(left < -4. && right > 8., "it shakes its head");
}

#[test]
fn clicks_pass_through_the_gap() {
    let rest = Clip::Idle.sample(0.);
    assert!(rest.contains(0., 0.4) && rest.contains(0., -0.5));
    assert!(!rest.contains(0.9, 0.9) && !rest.contains(-0.62, 0.05));
    assert!(!Clip::Fold.sample(1.).contains(0., 0.4));
}
