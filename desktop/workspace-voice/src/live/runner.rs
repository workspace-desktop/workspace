//! Run this on the helper's runtime. After each speech or Core event, call
//! dispatch, then select advance alongside the two input sockets. Neither
//! the speech loop nor Core waits for a model to finish.
use super::*;
use std::collections::HashMap;
use tokio::task::{AbortHandle, JoinSet};

enum Answer {
    Plan(
        Result<String, Failure>,
        Words,
        Option<Words>,
        Option<text::Cookie>,
    ),
    Review(Verdict),
}

/// A mark without a target. The task then says that the thing is not here.
const NOT_HERE: &str = r#"{"actions":[{"action":"circle","target":"","number":null}]}"#;

/// The text the planner wants to mark, unless it is plainly what was said.
fn marked_item(plan: &str, spoken: &str, said: Option<&str>) -> Option<String> {
    let plan = serde_json::from_str::<Plan>(plan).ok()?;
    let target = plan.actions.into_iter().find_map(|a| match a {
        Action::Circle { target, .. } | Action::Highlight { target, .. } => Some(target),
        _ => None,
    })?;
    let item = host::normalized(&target);
    let spoken = host::normalized(spoken);
    let named = item
        .split_whitespace()
        .any(|w| w.len() > 2 && w != "the" && spoken.split_whitespace().any(|s| s == w));
    let known = said.is_some_and(|s| host::normalized(s).contains(&item));
    (valid(&target, 120) && !item.is_empty() && !named && !known).then_some(target)
}

pub struct Runner {
    pub session: Session,
    model: Arc<Client>,
    jobs: JoinSet<(u64, Answer)>,
    judge: Arc<Judge>,
    running: HashMap<u64, AbortHandle>,
    warmed: Option<Instant>,
}

impl Runner {
    pub fn new(mut session: Session, model: Client) -> Self {
        session.enable_judge();
        Self {
            session,
            judge: Arc::new(Judge::default()),
            model: Arc::new(model),
            jobs: JoinSet::new(),
            running: HashMap::new(),
            warmed: None,
        }
    }

    /// The local checks unload after 15 seconds and take about three to load.
    /// Load them while the user still speaks.
    pub(super) fn warm(&mut self) {
        if !self.session.out.judge
            || self
                .warmed
                .is_some_and(|t| t.elapsed() < Duration::from_secs(12))
        {
            return;
        }
        self.warmed = Some(Instant::now());
        self.jobs.spawn(async {
            judge::warm().await;
            (0, Answer::Review(Verdict::Unavailable))
        });
    }

    /// Request `id` ends without an answer.
    #[cfg(test)]
    pub(super) fn break_off(&mut self, id: u64) {
        let handle = self.jobs.spawn(std::future::pending());
        handle.abort();
        self.running.insert(id, handle);
    }

    pub fn dispatch(&mut self) -> Vec<Effect> {
        let mut output = Vec::new();
        for effect in self.session.drain() {
            match effect {
                Effect::Infer(job) => {
                    let model = Arc::clone(&self.model);
                    let id = job.id;
                    let task = self
                        .session
                        .tasks
                        .iter()
                        .find(|t| matches!(t.pending,Some(Pending::Infer(n)) if n==id));
                    let picture = task.and_then(|t| t.picture.as_ref());
                    let controls = picture
                        .filter(|p| {
                            navigation::browser(p)
                                && self.session.out.judge
                                && !self.session.out.answers_only
                                && task.is_some_and(|t| {
                                    t.cookie.is_none()
                                        && t.preview.is_none()
                                        && t.ink.is_empty()
                                        && t.can_dismiss(&self.session.out)
                                })
                                && !self.session.tasks.iter().any(|t| {
                                    t.watching
                                        && !t.read_only
                                        && t.place == p.place
                                        && task.is_some_and(|current| current.id() != t.id())
                                })
                        })
                        .map(|p| p.boxes.clone());
                    let managed = task.is_some_and(|t| t.managed);
                    if let Some(c) = task
                        .and_then(|t| t.controls.as_ref())
                        .filter(|_| controls.is_some())
                    {
                        let nodes = c.nodes(picture.map_or(0, |p| p.frame));
                        let context = nodes
                            .iter()
                            .any(|n| n.name.to_lowercase().contains("cookie"));
                        let (rows, areas): (Vec<_>, Vec<_>) = nodes
                            .iter()
                            .filter(|n| !n.secret && n.role == live_tree::Role::Button)
                            .map(|n| (host::normalized(&n.name), n.area))
                            .unzip();
                        if let Some(choice @ (text::Cookie::Manage(_) | text::Cookie::Reject(_))) =
                            text::cookie_buttons(&rows, &areas, context, managed)
                        {
                            let handle = self.jobs.spawn(async move {
                                (
                                    id,
                                    Answer::Plan(
                                        Err(Failure::Invalid),
                                        Words::default(),
                                        None,
                                        Some(choice),
                                    ),
                                )
                            });
                            self.running.insert(id, handle);
                            continue;
                        }
                    }
                    let dims = picture.map(|p| (p.width, p.height));
                    let pixels = picture.filter(|_| text::available()).map(text::grey);
                    let labels = picture
                        .filter(|_| pixels.is_none() && model.independent_reader())
                        .and_then(|p| p.encode(None, &[], false));
                    let marks = task.filter(|t| t.read_only && t.ink.is_empty());
                    // The last answer named one price. A fresh look at the
                    // text can locate it without asking a planner again.
                    let mark = marks
                        .filter(|t| t.reference.is_some())
                        .and_then(|t| t.record.words.back())
                        .and_then(|s| price_mark(s));
                    let marks =
                        marks.is_some_and(|t| t.record.words.back().is_some_and(|s| marking(s)));
                    let asked = task
                        .filter(|_| marks && model.independent_reader())
                        .and_then(|t| Some((t.record.words.back()?.clone(), t.said.clone())));
                    let grey = picture.filter(|_| labels.is_some()).map(text::Grey::of);
                    let handle = self.jobs.spawn(async move {
                        if let Some(action) = mark {
                            let plan = json!({"actions":[{"action":action,"target":"price"}]});
                            let words = match &pixels {
                                Some(input) => text::read(input).await,
                                None => match &grey {
                                    Some(grey) => grey.places().await,
                                    None => Words::default(),
                                },
                            };
                            return (id, Answer::Plan(Ok(plan.to_string()), words, None, None));
                        }
                        let (mut plan, (mut words, choice)) =
                            tokio::join!(model.infer(job), async {
                                if let Some(input) = &pixels {
                                    let words = text::read(input).await;
                                    let choice = if let (Some(size), Some(boxes)) = (dims, controls)
                                    {
                                        text::cookie_choice(input, size, &boxes, &words, managed)
                                            .await
                                    } else {
                                        None
                                    };
                                    (words, choice)
                                } else {
                                    (Words::default(), None)
                                }
                            });
                        let claim = plan
                            .as_ref()
                            .ok()
                            .and_then(|s| serde_json::from_str::<Plan>(s).ok())
                            .and_then(|p| {
                                p.actions.into_iter().find_map(|a| match a {
                                    Action::Done { text, .. } | Action::Note { text, .. }
                                        if !text::supported(&text, "") =>
                                    {
                                        Some(text)
                                    }
                                    _ => None,
                                })
                            });
                        if let (Some((spoken, said)), Ok(answer)) = (asked, &plan) {
                            if let Some(item) = marked_item(answer, &spoken, said.as_deref()) {
                                if judge::unrelated(11434, &spoken, &item).await {
                                    plan = Ok(NOT_HERE.into());
                                }
                            }
                        }
                        let mut second = None;
                        if let Some(grey) = grey.as_ref().filter(|_| marks && claim.is_none()) {
                            words = grey.places().await;
                        }
                        if let Some(claim) = claim {
                            if let (Some(input), Some(size)) = (pixels, dims) {
                                second = Some(text::reread(&input, size, &words, &claim).await);
                            } else if let Some(clean) = labels {
                                words = text::labels(clean).await;
                                // "£1" at the edge can be the start of "£104".
                                let clipped = grey.as_ref().is_some_and(|g| g.clipped());
                                if let Some(grey) =
                                    grey.filter(|_| clipped || !words.checked(&claim))
                                {
                                    let rows = grey.rows().await;
                                    if clipped || !rows.price_rows().is_empty() {
                                        words = rows;
                                    }
                                }
                                second = Some(Words::default());
                            }
                        }
                        (id, Answer::Plan(plan, words, second, choice))
                    });
                    self.running.insert(id, handle);
                }
                Effect::Judge(id, review) => {
                    let judge = Arc::clone(&self.judge);
                    let handle = self.jobs.spawn(async move {
                        let verdict = judge.check(*review).await;
                        (id, Answer::Review(verdict))
                    });
                    self.running.insert(id, handle);
                }
                Effect::Cancel(id) => {
                    if let Some(h) = self.running.remove(&id) {
                        h.abort()
                    }
                }
                other => output.push(other),
            }
        }
        output
    }

    pub fn idle(&self) -> bool {
        self.running.is_empty() && self.session.deadline().is_none()
    }

    pub async fn advance(&mut self, pointer: &(dyn Pointer + Sync)) {
        let deadline = self.session.deadline();
        tokio::select! {
            result=self.jobs.join_next(),if !self.jobs.is_empty()=>{
                match result{
                    Some(Ok((id,answer)))=>{
                        self.running.remove(&id);
                        match answer {
                        Answer::Plan(plan,words,second,choice)=>{
                            if let Some(t)=self.session.tasks.iter_mut().find(|t|matches!(t.pending,Some(Pending::Infer(n)) if n==id)){
                                if let Some(address)=t.picture.as_ref().and_then(|p|words.address(p)) {
                                    t.record.page=Some(address);
                                }
                                if let Some(area)=choice {
                                    if t.dismiss_cookies(&mut self.session.out,area){return;}
                                }
                                t.words=words;
                                t.second_read=second;
                            }
                            self.session.reply(id,plan,pointer)
                        },
                        Answer::Review(verdict)=>self.session.reviewed(id,verdict),
                        }
                    }
                    Some(Err(e))=>{
                        let id=self.running.iter().find_map(|(&id,h)|(h.id()==e.id()).then_some(id));
                        if let Some(id)=id{
                            self.running.remove(&id);
                            // Only one of the two waits for this number.
                            self.session.reviewed(id,Verdict::Unavailable);
                            self.session.reply(id,Err(Failure::Unavailable),pointer);
                        }
                    }
                    None=>{}
                }
            }
            _=async {
                if let Some(until)=deadline {tokio::time::sleep_until(until.into()).await}
                else {std::future::pending::<()>().await}
            }=>self.session.expire(),
        }
    }
}

#[test]
fn only_a_surprising_mark_is_compared_with_the_request() {
    let plan =
        |target| json!({"actions":[{"action":"circle","target":target,"number":2}]}).to_string();
    let item = |target, said| marked_item(&plan(target), "Circle the cooking time.", said);
    assert_eq!(item("Search", None).as_deref(), Some("Search"));
    assert_eq!(item("Cooking time: 24", None), None);
    assert_eq!(item("24 minutes", Some("Weekday soup: 24 minutes")), None);
    let none = serde_json::from_str::<Plan>(NOT_HERE).unwrap();
    assert!(matches!(&none.actions[..], [Action::Circle { target, .. }] if target.is_empty()));
}
