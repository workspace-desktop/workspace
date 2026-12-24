# Live reflex

Game pilot for fresh BGRA frames. Core supplies changed frames and checks every
proposed step. This library never opens the display or injects input.

## Playing between model replies

For a first-person survival game, ask the planner once for the eight
question and action pairs in [the travel example](examples/travel.json).
The goal and controls belong in that request. Each question must be
answerable from one picture. A picture alone cannot establish speed or a
fall. Check motion over time before relying on such a question.

Use `play::Play::parse(json, harvest)` on the task worker, or `pilot::Pilot::new`
for the worker pair used by `workspace-voice`. Set `harvest` only when the task allows
collecting wood. This preset assumes a water bucket in slot 1 and a crosshair in
the middle of the picture. Verify the controls and inventory before using it. It
cannot equip a missing bucket.

* Keep one request in flight for `play.questions()`. When it finishes, call
  `play.answer(capture_ns, &scores)` with the original capture time. Skip
  superseded replies. Stop on model errors. Start the next request on the
  newest picture and discard pending replies when replacing the plan.
* On every new picture call `play.decide(&frame, now_ns, sight)`. It
  releases input on late evidence or a pixel hazard, and on an unknown scene
  unless a confirmed tree is in reach or a retreat from a monster is not over.
  A picture expires at 120 ms and a model observation at 350 ms.
  Each hold lasts at most 180 ms. Keep the task deadline and cancellation
  checks in the caller. A refresh requests one new plan on an unknown
  scene. The caller can keep using recognized scenes until it swaps plans.
* Use `model::point` on a slower worker for a named object, such as a trunk
  or a cave exit. Recheck the point after camera movement. `play::track`
  searches a patch around the predicted position in the next picture.
  Drop a lost point. `play::aim` returns the relative mouse correction.
  Only pass a confirmed tree as `Sight::target` for harvesting. A stale
  prediction or a model coordinate alone cannot confirm a target.
* `play::Palette::learn` samples a confirmed crop and rejects common
  background colors. Use `coverage` on the path ahead for a fast stop.
  Both crop coordinates and the returned fraction are in thousandths.
  Recheck the example after lighting or texture changes.
