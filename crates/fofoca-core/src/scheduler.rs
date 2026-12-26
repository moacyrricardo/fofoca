//! Processing queues tied to resources (spec 028). One queue per process (`asr`, `llm`,
//! `diarize`, `disk`); a step of a meeting's graph starts when all its inputs exist and its
//! resource is free. [`next`] is the pure planning (which ready steps start now, given what's
//! running, the live recording and the user's settings); [`Scheduler`] runs it.

use anyhow::{Context, Result};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::config::{Config, Device, Layout};
use crate::pipeline::{self, Models, Outcome, Step, StepCtx};
use crate::servers::ModelServer;
use crate::store::Store;

/// The process a step belongs to. `asr`, `llm` and `diarize` run one step at a time; `disk`
/// (light work: retention, the merge, naming lines, an import's ffmpeg) runs any number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Queue {
    Asr,
    Llm,
    Diarize,
    Disk,
}

impl Queue {
    pub fn of(step: Step) -> Queue {
        match step {
            Step::TrackCall | Step::TrackYou => Queue::Asr,
            Step::Notes => Queue::Llm,
            Step::Diarize => Queue::Diarize,
            Step::Convert | Step::Screenshots | Step::Merge | Step::Speakers | Step::Retention => Queue::Disk,
        }
    }
    fn serial(self) -> bool {
        self != Queue::Disk
    }
}

/// A model that can sit on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    Whisper,
    Llm,
}

/// What a step needs to run (D2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// Its model on the GPU.
    Gpu(Model),
    /// The heavy CPU slot: diarization, Whisper or the text model on the CPU, ffmpeg.
    Cpu,
    /// A little CPU (a merge, voices on lines): never waits.
    Light,
    /// File work: never waits.
    Disk,
}

impl Need {
    /// The chip shown next to the step: `gpu`, `cpu` or `disk`.
    pub fn chip(self) -> &'static str {
        match self {
            Need::Gpu(_) => "gpu",
            Need::Cpu | Need::Light => "cpu",
            Need::Disk => "disk",
        }
    }
}

fn on(device: Device, model: Model) -> Need {
    match device {
        Device::Gpu => Need::Gpu(model),
        Device::Cpu => Need::Cpu,
    }
}

/// The resource of a step, from spec 015's settings as they are (D12): after-call Whisper where
/// the per-track transcript runs today, the text model on `workflow.notes_device`, diarization
/// on the CPU. The one place a later per-process "run on" setting changes.
pub fn resources_for(step: Step, cfg: &Config) -> Need {
    match step {
        Step::TrackCall | Step::TrackYou => on(cfg.live_devices().0, Model::Whisper),
        Step::Notes => on(cfg.workflow.notes_device, Model::Llm),
        Step::Diarize | Step::Convert => Need::Cpu,
        Step::Merge | Step::Speakers => Need::Light,
        Step::Screenshots | Step::Retention => Need::Disk,
    }
}

/// What a live recording holds (D4, D6), from the settings it started with.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct LiveLane {
    /// Models the live lane runs on the GPU (Whisper; the text model with a live summary).
    pub gpu: Vec<Model>,
}

impl LiveLane {
    pub fn from_config(cfg: &Config) -> LiveLane {
        let mut gpu = Vec::new();
        if cfg.workflow.live_transcript {
            let (asr, llm) = cfg.live_devices();
            if asr == Device::Gpu {
                gpu.push(Model::Whisper);
            }
            if cfg.live_summary() && llm == Device::Gpu {
                gpu.push(Model::Llm);
            }
        }
        LiveLane { gpu }
    }
}

/// Who asked for a step (D7): the user now, or the after-call work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    /// A Retry, Retranscribe, an import: the user waits for it.
    User = 1,
    /// After-call steps, oldest meeting first.
    AfterCall = 2,
}

/// A step whose inputs exist and that is waiting to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepState {
    pub meeting: String,
    pub step: Step,
    pub class: Class,
    /// RFC 3339; the meeting's `queued_at`.
    pub queued_at: String,
}

/// What runs now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Busy {
    /// Models of running steps that are on the GPU.
    pub gpu: Vec<Model>,
    /// A running step holds the heavy CPU slot.
    pub cpu: bool,
    /// Serial queues with a running step.
    pub queues: Vec<Queue>,
    /// Models kept loaded on the GPU between steps: their steps go first (D7).
    pub loaded: Vec<Model>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRef {
    pub meeting: String,
    pub step: Step,
}

/// Can `model` go on the GPU next to what's there? One model at a time, except `gpu_both`
/// (one Whisper and one text model). A live lane on the GPU takes all of it, except in
/// `gpu_both`, where it takes only its own models.
pub fn gpu_fits(model: Model, running: &[Model], live: Option<&LiveLane>, layout: Layout) -> bool {
    let live_gpu: &[Model] = live.map_or(&[], |l| &l.gpu);
    if layout == Layout::GpuBoth {
        !running.contains(&model) && !live_gpu.contains(&model)
    } else {
        running.is_empty() && live_gpu.is_empty()
    }
}

/// Whether a step needing `need` may run next to the live lane at all (for cancelling, D5).
pub fn allowed_while_live(need: Need, live: &LiveLane, layout: Layout) -> bool {
    match need {
        Need::Gpu(m) => gpu_fits(m, &[], Some(live), layout),
        Need::Cpu => false, // D6: no heavy CPU work while recording
        Need::Light | Need::Disk => true,
    }
}

/// Which of the `ready` steps start now (D2–D7). Steps are taken by class, then (in the same
/// class) the loaded model's steps, then oldest meeting, then graph order; each is started if
/// its queue and its resource are free, and counts as running for the ones after it.
pub fn next(ready: &[StepState], busy: &Busy, live: Option<&LiveLane>, cfg: &Config) -> Vec<StepRef> {
    let layout = cfg.workflow.layout;
    let mut order: Vec<(&StepState, Need)> = ready.iter().map(|s| (s, resources_for(s.step, cfg))).collect();
    let loaded = |need: Need| matches!(need, Need::Gpu(m) if busy.loaded.contains(&m));
    order.sort_by(|(a, na), (b, nb)| {
        a.class
            .cmp(&b.class)
            .then(loaded(*nb).cmp(&loaded(*na)))
            .then(a.queued_at.cmp(&b.queued_at))
            .then(a.meeting.cmp(&b.meeting))
            .then(a.step.cmp(&b.step))
    });
    let mut gpu = busy.gpu.clone();
    let mut cpu = busy.cpu || live.is_some();
    let mut queues = busy.queues.clone();
    let mut out = Vec::new();
    for (s, need) in order {
        let queue = Queue::of(s.step);
        if queue.serial() && queues.contains(&queue) {
            continue;
        }
        let ok = match need {
            Need::Gpu(m) => gpu_fits(m, &gpu, live, layout),
            Need::Cpu => !cpu,
            Need::Light | Need::Disk => true,
        };
        if !ok {
            continue;
        }
        match need {
            Need::Gpu(m) => gpu.push(m),
            Need::Cpu => cpu = true,
            _ => {}
        }
        if queue.serial() {
            queues.push(queue);
        }
        out.push(StepRef { meeting: s.meeting.clone(), step: s.step });
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The runner: a thread that owns the queues, plans on every change, and runs each started step
// on a worker thread. Whisper and the text model each have a worker thread that lives as long as
// the scheduler, so the model server it keeps loaded between steps isn't killed when a step ends
// (spec 013: a server dies with the thread that started it). Other steps get a thread each.

/// Runs one step. The app uses [`PipelineSteps`]; tests use a stand-in.
pub trait Executor: Send + Sync + 'static {
    fn run(&self, store: &Store, cfg: &Config, id: &str, step: Step, ctx: &StepCtx) -> Result<Outcome>;
}

/// The real steps (`pipeline::run_step`).
pub struct PipelineSteps;

impl Executor for PipelineSteps {
    fn run(&self, store: &Store, cfg: &Config, id: &str, step: Step, ctx: &StepCtx) -> Result<Outcome> {
        pipeline::run_step(store, cfg, id, step, ctx)
    }
}

#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Waiting,
    Running,
    Done,
    Skipped,
    Failed,
}

/// One step as the UI shows it.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct StepView {
    pub id: String,
    pub state: StepStatus,
    /// 0..=1 while running, when known.
    pub progress: f64,
    /// `gpu`, `cpu` or `disk`.
    pub resource: String,
    /// Why it was skipped or failed, or a notice it left.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Emitted on every state change of a meeting's steps (D10).
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct ProcessingEvent {
    pub meeting_id: String,
    pub steps: Vec<StepView>,
    /// The failed step's error, when one failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl ProcessingEvent {
    /// Every step is done or skipped.
    pub fn finished(&self) -> bool {
        self.steps.iter().all(|s| matches!(s.state, StepStatus::Done | StepStatus::Skipped))
    }
}

/// Shown on a step dropped with its re-run (spec 028, D8).
const DROPPED: &str = "Not run: the new transcript had nothing new, so the earlier results are kept.";

pub type ProcessingSink = Arc<dyn Fn(ProcessingEvent) + Send + Sync>;
/// Read when a step starts, so Settings changes apply to the next step (D2).
pub type ConfigSource = Arc<dyn Fn() -> Config + Send + Sync>;

struct Slot {
    step: Step,
    status: StepStatus,
    progress: f64,
    message: Option<String>,
    /// While running: set to stop it.
    cancel: Option<Arc<AtomicBool>>,
    /// While running: what it holds.
    need: Option<Need>,
    /// Dropped with its re-run while running (cancelled): whatever it returns, it ends skipped,
    /// never back in a queue or offered for Retry (spec 028, D8).
    dropped: bool,
}

struct Work {
    id: String,
    class: Class,
    queued_at: String,
    /// The graph its steps were started for: an outcome for another one is not recorded.
    graph: u64,
    slots: Vec<Slot>,
}

impl Work {
    fn pending(&self, step: Step) -> bool {
        self.slots.iter().any(|s| s.step == step && matches!(s.status, StepStatus::Waiting | StepStatus::Running | StepStatus::Failed))
    }
    fn view(&self, cfg: &Config) -> ProcessingEvent {
        ProcessingEvent {
            meeting_id: self.id.clone(),
            steps: self
                .slots
                .iter()
                .map(|s| StepView {
                    id: s.step.id().into(),
                    state: s.status,
                    progress: s.progress,
                    resource: s.need.unwrap_or_else(|| resources_for(s.step, cfg)).chip().into(),
                    message: s.message.clone(),
                })
                .collect(),
            error: self.slots.iter().find(|s| s.status == StepStatus::Failed).and_then(|s| s.message.clone()),
        }
    }
}

#[derive(Default)]
struct State {
    work: Vec<Work>,
    /// Meetings held by a run outside the queue ([`Scheduler::hold`]).
    held: std::collections::HashSet<String>,
    live: Option<LiveLane>,
    stopping: bool,
}

/// Why a graph or a run outside the queue is refused: something else holds the meeting.
pub const BUSY: &str = "this meeting is already being processed — try again when it finishes";

/// A meeting held by [`Scheduler::hold`]; released when dropped, also when the run fails or panics.
pub struct Hold {
    inner: Arc<Inner>,
    id: String,
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner()).held.remove(&self.id);
        self.inner.changed.notify_all();
    }
}

type Job = Box<dyn FnOnce(&Models) + Send>;

/// A worker thread that keeps one model loaded between its steps.
struct Lane {
    tx: Mutex<Sender<Job>>,
    models: Arc<Models>,
    model: Model,
}

impl Lane {
    fn start(name: &str, model: Model) -> Lane {
        let (tx, rx) = mpsc::channel::<Job>();
        let models = Arc::new(Models::new());
        let held = models.clone();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for job in rx {
                    job(&held);
                }
                drop(held.evict());
            })
            .expect("starting a processing thread");
        Lane { tx: Mutex::new(tx), models, model }
    }
    /// The loaded model, as the resource it holds.
    fn holds(&self) -> Option<Need> {
        self.models.loaded().map(|(_, device)| match device {
            Device::Gpu => Need::Gpu(self.model),
            Device::Cpu => Need::Cpu,
        })
    }
}

struct Inner {
    store: Store,
    cfg: ConfigSource,
    emit: ProcessingSink,
    exec: Arc<dyn Executor>,
    state: Mutex<State>,
    changed: Condvar,
    asr: Lane,
    llm: Lane,
}

/// The processing scheduler (spec 028). Lives as long as the app.
pub struct Scheduler {
    inner: Arc<Inner>,
}

impl Scheduler {
    /// Start the scheduler with the real steps and queue the work a quit or a crash left
    /// (meetings with `finished` and a non-empty `queued`, D8).
    pub fn start(store: Store, cfg: ConfigSource, emit: ProcessingSink) -> Scheduler {
        Self::start_with(store, cfg, emit, Arc::new(PipelineSteps))
    }

    pub fn start_with(store: Store, cfg: ConfigSource, emit: ProcessingSink, exec: Arc<dyn Executor>) -> Scheduler {
        let inner = Arc::new(Inner {
            store,
            cfg,
            emit,
            exec,
            state: Mutex::new(State::default()),
            changed: Condvar::new(),
            asr: Lane::start("asr", Model::Whisper),
            llm: Lane::start("llm", Model::Llm),
        });
        let runner = inner.clone();
        std::thread::Builder::new().name("scheduler".into()).spawn(move || runner.run()).expect("starting the scheduler");
        let s = Scheduler { inner };
        s.resume();
        s
    }

    fn resume(&self) {
        let Ok(list) = self.inner.store.list(None) else { return };
        for m in list.iter().filter(|m| m.finished && !m.queued.is_empty()) {
            if let Err(e) = self.enqueue(&m.id, Class::AfterCall) {
                eprintln!("re-queueing a meeting's processing: {e:#}");
            }
        }
    }

    /// Hand a meeting's queued steps (already written in its `meta.json`) to the scheduler.
    pub fn enqueue(&self, id: &str, class: Class) -> Result<()> {
        let meta = self.inner.store.load(id)?.meta;
        let queued = pipeline::queued_steps(&meta);
        if queued.is_empty() {
            return Ok(());
        }
        let cfg = (self.inner.cfg)();
        let mut st = self.inner.state.lock().unwrap();
        anyhow::ensure!(!st.work.iter().any(|w| w.id == id), "processing already queued for this meeting");
        anyhow::ensure!(!st.held.contains(id), BUSY);
        let has = |list: &[String], s: Step| list.iter().any(|x| x == s.id());
        let slots = Step::ALL
            .into_iter()
            .filter_map(|step| {
                let status = if queued.contains(&step) {
                    StepStatus::Waiting
                } else if has(&meta.skipped, step) {
                    StepStatus::Skipped
                } else if has(&meta.steps_done, step) {
                    StepStatus::Done
                } else {
                    return None;
                };
                Some(Slot { step, status, progress: if status == StepStatus::Waiting { 0.0 } else { 1.0 }, message: None, cancel: None, need: None, dropped: false })
            })
            .collect();
        let work = Work { id: id.into(), class, queued_at: meta.queued_at.unwrap_or_default(), graph: meta.graph, slots };
        (self.inner.emit)(work.view(&cfg));
        st.work.push(work);
        self.inner.changed.notify_all();
        Ok(())
    }

    /// Run a failed step again, before other work (D7 class 1).
    pub fn retry(&self, id: &str, step: Step) -> Result<()> {
        let cfg = (self.inner.cfg)();
        let mut st = self.inner.state.lock().unwrap();
        let work = st.work.iter_mut().find(|w| w.id == id).context("this meeting has nothing being processed")?;
        let slot = work.slots.iter_mut().find(|s| s.step == step && s.status == StepStatus::Failed).context("that step hasn't failed")?;
        slot.status = StepStatus::Waiting;
        slot.message = None;
        slot.progress = 0.0;
        work.class = Class::User;
        (self.inner.emit)(work.view(&cfg));
        self.inner.changed.notify_all();
        Ok(())
    }

    /// A recording started (`on`) or ended. Starting cancels every running step that holds a
    /// resource the live lane takes and puts it back in its queue (D5); returns at once.
    pub fn recording(&self, on: bool, cfg: &Config) {
        let mut stopped = Vec::new();
        {
            let mut st = self.inner.state.lock().unwrap();
            if on {
                let lane = LiveLane::from_config(cfg);
                let layout = cfg.workflow.layout;
                let mut cancelled_queues = Vec::new();
                for w in &st.work {
                    for s in &w.slots {
                        if let (Some(cancel), Some(need)) = (&s.cancel, s.need) {
                            if !allowed_while_live(need, &lane, layout) {
                                cancel.store(true, Ordering::SeqCst);
                                cancelled_queues.push(Queue::of(s.step));
                            }
                        }
                    }
                }
                for (lane_q, l) in [(Queue::Asr, &self.inner.asr), (Queue::Llm, &self.inner.llm)] {
                    let in_use = cancelled_queues.contains(&lane_q);
                    if in_use || l.holds().is_some_and(|need| !allowed_while_live(need, &lane, layout)) {
                        stopped.extend(l.models.evict());
                    }
                }
                st.live = Some(lane);
            } else {
                st.live = None;
            }
            self.inner.changed.notify_all();
        }
        drop(stopped); // stops the servers (outside the lock)
    }

    /// Wait until the steps cancelled by a recording start have stopped (at most `timeout`).
    /// True when they all did.
    pub fn wait_released(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut st = self.inner.state.lock().unwrap();
        loop {
            let busy = st.work.iter().flat_map(|w| &w.slots).any(|s| s.cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)));
            let now = Instant::now();
            if !busy {
                return true;
            }
            if now >= deadline {
                return false;
            }
            st = self.inner.changed.wait_timeout(st, deadline - now).unwrap().0;
        }
    }

    /// The meeting has steps queued, running or failed here, or a run outside the queue holds it.
    pub fn is_pending(&self, id: &str) -> bool {
        let st = self.inner.state.lock().unwrap();
        st.held.contains(id) || st.work.iter().any(|w| w.id == id)
    }

    /// Hold a meeting for a run outside the queue, such as separating its speakers again from
    /// the Speakers tab (spec 025). A held meeting counts as pending: no graph is queued for it and
    /// no other run can hold it until the [`Hold`] is dropped, and a meeting with steps here can't
    /// be held. So two runs never read a meeting's choices and write their results over each other.
    pub fn hold(&self, id: &str) -> Result<Hold> {
        let mut st = self.inner.state.lock().unwrap();
        anyhow::ensure!(!st.work.iter().any(|w| w.id == id) && st.held.insert(id.to_owned()), BUSY);
        Ok(Hold { inner: self.inner.clone(), id: id.to_owned() })
    }

    /// Meetings still being processed (the quit dialog's count).
    pub fn pending_count(&self) -> usize {
        self.inner.state.lock().unwrap().work.len()
    }

    /// Every meeting being processed, as events (for a UI that just opened).
    pub fn snapshot(&self) -> Vec<ProcessingEvent> {
        let cfg = (self.inner.cfg)();
        self.inner.state.lock().unwrap().work.iter().map(|w| w.view(&cfg)).collect()
    }
}

impl Drop for Scheduler {
    /// Running steps are abandoned: they leave no output and stay queued for the next start.
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap();
        st.stopping = true;
        for s in st.work.iter().flat_map(|w| &w.slots) {
            if let Some(c) = &s.cancel {
                c.store(true, Ordering::SeqCst);
            }
        }
        self.inner.changed.notify_all();
        drop(st);
        drop(self.inner.asr.models.evict());
        drop(self.inner.llm.models.evict());
    }
}

impl Inner {
    fn run(self: Arc<Self>) {
        loop {
            let cfg = (self.cfg)();
            let st = self.state.lock().unwrap();
            if st.stopping {
                return;
            }
            let (st, stopped) = self.plan(st, &cfg);
            drop(stopped);
            if st.stopping {
                return;
            }
            let _ = self.changed.wait_timeout(st, Duration::from_millis(500)).unwrap();
        }
    }

    /// Start what `next` says; returns servers to stop.
    fn plan<'a>(self: &Arc<Self>, mut st: MutexGuard<'a, State>, cfg: &Config) -> (MutexGuard<'a, State>, Vec<ModelServer>) {
        let mut ready = Vec::new();
        let mut busy = Busy::default();
        for w in &st.work {
            for s in &w.slots {
                match s.status {
                    StepStatus::Running => {
                        match s.need {
                            Some(Need::Gpu(m)) => busy.gpu.push(m),
                            Some(Need::Cpu) => busy.cpu = true,
                            _ => {}
                        }
                        let q = Queue::of(s.step);
                        if q.serial() {
                            busy.queues.push(q);
                        }
                    }
                    StepStatus::Waiting if s.step.needs().iter().all(|n| !w.pending(*n)) => {
                        ready.push(StepState { meeting: w.id.clone(), step: s.step, class: w.class, queued_at: w.queued_at.clone() });
                    }
                    _ => {}
                }
            }
        }
        for l in [&self.asr, &self.llm] {
            if let Some(Need::Gpu(m)) = l.holds() {
                busy.loaded.push(m);
            }
        }
        let mut stopped = Vec::new();
        for pick in next(&ready, &busy, st.live.as_ref(), cfg) {
            let need = resources_for(pick.step, cfg);
            // One model on the GPU: an idle server of the other model makes room.
            if let Need::Gpu(m) = need {
                if cfg.workflow.layout != Layout::GpuBoth {
                    for l in [&self.asr, &self.llm] {
                        if l.model != m && matches!(l.holds(), Some(Need::Gpu(_))) {
                            stopped.extend(l.models.evict());
                        }
                    }
                }
            }
            let Some(w) = st.work.iter_mut().find(|w| w.id == pick.meeting) else { continue };
            let Some(slot) = w.slots.iter_mut().find(|s| s.step == pick.step) else { continue };
            let cancel = Arc::new(AtomicBool::new(false));
            slot.status = StepStatus::Running;
            slot.progress = 0.0;
            slot.message = None;
            slot.need = Some(need);
            slot.cancel = Some(cancel.clone());
            (self.emit)(w.view(cfg));
            let graph = w.graph;
            self.dispatch(pick, graph, cancel, cfg.clone());
        }
        // A model nobody is going to use stays loaded no longer.
        for (q, l) in [(Queue::Asr, &self.asr), (Queue::Llm, &self.llm)] {
            let wanted = st.work.iter().flat_map(|w| &w.slots).any(|s| Queue::of(s.step) == q && matches!(s.status, StepStatus::Waiting | StepStatus::Running));
            if !wanted && l.holds().is_some() {
                stopped.extend(l.models.evict());
            }
        }
        (st, stopped)
    }

    fn dispatch(self: &Arc<Self>, pick: StepRef, graph: u64, cancel: Arc<AtomicBool>, cfg: Config) {
        let inner = self.clone();
        let job: Job = Box::new(move |models: &Models| {
            let (id, step) = (pick.meeting, pick.step);
            let progress = |f: f64| inner.progress(&id, step, f);
            let ctx = StepCtx { cancel: &cancel, progress: &progress, models, graph: Some(graph) };
            let result = inner.exec.run(&inner.store, &cfg, &id, step, &ctx).and_then(|o| pipeline::record_run_outcome(&inner.store, &id, step, &o, graph).map(|m| (o, m.map(|m| m.queued))));
            inner.finish(&id, step, &cancel, result);
        });
        match Queue::of(pick.step) {
            Queue::Asr => self.send(&self.asr, job),
            Queue::Llm => self.send(&self.llm, job),
            _ => {
                let spawned = std::thread::Builder::new().name("step".into()).spawn(move || job(&Models::new()));
                if let Err(e) = spawned {
                    eprintln!("starting a processing step: {e}");
                }
            }
        }
    }

    fn send(&self, lane: &Lane, job: Job) {
        if lane.tx.lock().unwrap().send(job).is_err() {
            eprintln!("a processing thread is gone");
        }
    }

    fn progress(&self, id: &str, step: Step, fraction: f64) {
        let cfg = (self.cfg)();
        let mut st = self.state.lock().unwrap();
        let Some(w) = st.work.iter_mut().find(|w| w.id == id) else { return };
        let Some(s) = w.slots.iter_mut().find(|s| s.step == step && s.status == StepStatus::Running) else { return };
        if (fraction - s.progress).abs() >= 0.01 {
            s.progress = fraction.clamp(0.0, 1.0);
            (self.emit)(w.view(&cfg));
        }
    }

    /// `result` carries, on success, the meeting's `queued` after the outcome was written: a
    /// waiting step no longer in it was dropped (a re-run with nothing new) and is shown skipped.
    /// `None` in place of `queued`: the step's run is over (dropped or replaced), so its outcome
    /// wasn't recorded and it is shown skipped.
    fn finish(&self, id: &str, step: Step, cancel: &AtomicBool, result: Result<(Outcome, Option<Vec<String>>)>) {
        let cfg = (self.cfg)();
        let mut st = self.state.lock().unwrap();
        let Some(wi) = st.work.iter().position(|w| w.id == id) else { return };
        let w = &mut st.work[wi];
        let Some(s) = w.slots.iter_mut().find(|s| s.step == step) else { return };
        s.cancel = None;
        s.need = None;
        let still_queued = result.as_ref().ok().and_then(|(_, q)| q.clone());
        let over = s.dropped || matches!(result, Ok((_, None)));
        match result.map(|(o, _)| o) {
            _ if over => {
                s.status = StepStatus::Skipped;
                s.progress = 1.0;
                s.message = Some(DROPPED.into());
            }
            Ok(Outcome::Done(message)) => {
                s.status = StepStatus::Done;
                s.progress = 1.0;
                s.message = message;
            }
            Ok(Outcome::Skipped(why)) => {
                s.status = StepStatus::Skipped;
                s.progress = 1.0;
                s.message = Some(why);
            }
            // Cancelled: nothing of it is kept; it goes back to its queue (D5).
            Err(_) if cancel.load(Ordering::SeqCst) => {
                s.status = StepStatus::Waiting;
                s.progress = 0.0;
            }
            Err(e) => {
                s.status = StepStatus::Failed;
                s.message = Some(format!("{e:#}"));
            }
        }
        // The outcome dropped the rest of the graph (a re-run with nothing new): its waiting and
        // failed steps go with it, and a running one is cancelled and retired when it returns.
        if let Some(queued) = still_queued {
            for s in w.slots.iter_mut().filter(|s| !queued.iter().any(|q| q == s.step.id())) {
                match s.status {
                    StepStatus::Waiting | StepStatus::Failed => {
                        s.status = StepStatus::Skipped;
                        s.progress = 1.0;
                        s.message = Some(DROPPED.into());
                    }
                    StepStatus::Running => {
                        s.dropped = true;
                        if let Some(c) = &s.cancel {
                            c.store(true, Ordering::SeqCst);
                        }
                    }
                    _ => {}
                }
            }
        }
        let view = w.view(&cfg);
        let finished = view.finished();
        (self.emit)(view);
        if finished {
            st.work.remove(wi);
        }
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Step::*;

    fn cfg(layout: Layout) -> Config {
        let mut c = Config::default();
        c.workflow.layout = layout;
        let (asr, llm) = layout.devices();
        c.workflow.live_device = asr;
        c.workflow.notes_device = llm;
        c
    }
    fn ready(meeting: &str, at: &str, class: Class, steps: &[Step]) -> Vec<StepState> {
        steps.iter().map(|&step| StepState { meeting: meeting.into(), step, class, queued_at: at.into() }).collect()
    }
    fn started(r: &[StepRef]) -> Vec<(&str, Step)> {
        r.iter().map(|s| (s.meeting.as_str(), s.step)).collect()
    }
    /// Run the planner like the runner does: start what it says, finish, repeat — and return the
    /// rounds. `needs` is the graph (each step done only after what it needs is done).
    fn rounds(c: &Config, graph: &[Step]) -> Vec<Vec<Step>> {
        let mut done: Vec<Step> = Vec::new();
        let mut out = Vec::new();
        while done.len() < graph.len() {
            let r: Vec<Step> = graph.iter().copied().filter(|s| !done.contains(s) && s.needs().iter().all(|n| !graph.contains(n) || done.contains(n))).collect();
            let picked: Vec<Step> = next(&ready("m", "t", Class::AfterCall, &r), &Busy::default(), None, c).into_iter().map(|s| s.step).collect();
            assert!(!picked.is_empty(), "stuck with {r:?}");
            done.extend(&picked);
            out.push(picked);
        }
        out
    }

    #[test]
    fn swap_at_stop_runs_the_call_track_and_diarization_together() {
        let c = cfg(Layout::Swap);
        let all = [TrackCall, TrackYou, Diarize];
        assert_eq!(started(&next(&ready("m", "t", Class::AfterCall, &all), &Busy::default(), None, &c)), [("m", TrackCall), ("m", Diarize)]);
        // notes waits for speakers (it is not ready before), then for the GPU
        let graph = [TrackCall, TrackYou, Merge, Diarize, Speakers, Notes, Retention];
        assert_eq!(rounds(&c, &graph), [vec![TrackCall, Diarize], vec![TrackYou], vec![Merge], vec![Speakers], vec![Notes], vec![Retention]]);
    }

    #[test]
    fn gpu_whisper_with_cpu_text_model() {
        let c = cfg(Layout::GpuTranscript);
        assert_eq!((resources_for(TrackYou, &c), resources_for(Notes, &c)), (Need::Gpu(Model::Whisper), Need::Cpu));
        // after track_call: track_you (GPU) and diarize (CPU) together
        let busy = Busy { gpu: vec![Model::Whisper], queues: vec![Queue::Asr], ..Default::default() };
        assert_eq!(next(&ready("m", "t", Class::AfterCall, &[TrackYou, Diarize]), &busy, None, &c).len(), 1, "the asr queue is busy");
        assert_eq!(started(&next(&ready("m", "t", Class::AfterCall, &[TrackYou, Diarize]), &Busy::default(), None, &c)), [("m", TrackYou), ("m", Diarize)]);
        // notes (CPU) waits for the CPU, not for the GPU
        let cpu_busy = Busy { cpu: true, queues: vec![Queue::Diarize], ..Default::default() };
        assert!(next(&ready("m2", "t", Class::AfterCall, &[Notes]), &cpu_busy, None, &c).is_empty());
        let gpu_busy = Busy { gpu: vec![Model::Whisper], queues: vec![Queue::Asr], ..Default::default() };
        assert_eq!(next(&ready("m2", "t", Class::AfterCall, &[Notes]), &gpu_busy, None, &c).len(), 1);
    }

    #[test]
    fn all_cpu_runs_one_heavy_step_at_a_time() {
        let c = cfg(Layout::Cpu);
        let graph = [TrackCall, TrackYou, Merge, Diarize, Speakers, Notes, Retention];
        for round in rounds(&c, &graph) {
            let heavy = round.iter().filter(|s| resources_for(**s, &c) == Need::Cpu).count();
            assert!(heavy <= 1, "{round:?}");
        }
        assert_eq!(rounds(&c, &graph)[0], [TrackCall]);
    }

    #[test]
    fn a_live_recording_takes_the_gpu_and_the_heavy_cpu_slot() {
        let all = [TrackCall, Diarize, Notes, Merge, Retention];
        let r = ready("m", "t", Class::AfterCall, &all);
        let c = cfg(Layout::Swap);
        let live = LiveLane::from_config(&c);
        assert_eq!(live.gpu, [Model::Whisper, Model::Llm]);
        assert_eq!(started(&next(&r, &Busy::default(), Some(&live), &c)), [("m", Merge), ("m", Retention)], "only light and disk work");
        // the live lane is all on the CPU: GPU steps may run, the heavy CPU slot is still taken
        let mut cpu_live = cfg(Layout::Cpu);
        cpu_live.workflow.notes_device = Device::Gpu;
        cpu_live.workflow.live_device = Device::Cpu;
        let live = LiveLane::from_config(&cpu_live);
        assert!(live.gpu.is_empty());
        assert_eq!(started(&next(&r, &Busy::default(), Some(&live), &cpu_live)), [("m", Merge), ("m", Notes), ("m", Retention)]);
        // gpu_both, live transcript only: the text model's slot is free
        let mut both = cfg(Layout::GpuBoth);
        both.workflow.live_summary = false;
        let live = LiveLane::from_config(&both);
        assert_eq!(live.gpu, [Model::Whisper]);
        let plan = next(&r, &Busy::default(), Some(&live), &both);
        let picked = started(&plan);
        assert!(picked.contains(&("m", Notes)) && !picked.contains(&("m", TrackCall)) && !picked.contains(&("m", Diarize)));
        assert!(!allowed_while_live(Need::Gpu(Model::Whisper), &live, Layout::GpuBoth));
        assert!(allowed_while_live(Need::Gpu(Model::Llm), &live, Layout::GpuBoth));
        assert!(!allowed_while_live(Need::Cpu, &LiveLane::default(), Layout::Cpu));
        // spec 027's stop scan is disk work: it runs during the next recording too
        let shots = ready("m", "t", Class::AfterCall, &[Screenshots, Diarize]);
        let live = LiveLane::from_config(&c);
        assert_eq!(started(&next(&shots, &Busy::default(), Some(&live), &c)), [("m", Screenshots)]);
        assert_eq!(resources_for(Screenshots, &c), Need::Disk);
    }

    #[test]
    fn gpu_both_runs_whisper_and_the_text_model_together() {
        let c = cfg(Layout::GpuBoth);
        let mut r = ready("a", "1", Class::AfterCall, &[TrackCall]);
        r.extend(ready("b", "2", Class::AfterCall, &[Notes]));
        assert_eq!(next(&r, &Busy::default(), None, &c).len(), 2);
        assert_eq!(next(&r, &Busy::default(), None, &cfg(Layout::Swap)).len(), 1);
    }

    #[test]
    fn order_is_class_then_loaded_model_then_oldest_meeting() {
        let c = cfg(Layout::Swap);
        let mut r = ready("old", "2026-11-20T09:00:00-03:00", Class::AfterCall, &[TrackCall]);
        r.extend(ready("new", "2026-11-20T10:00:00-03:00", Class::AfterCall, &[TrackCall]));
        assert_eq!(started(&next(&r, &Busy::default(), None, &c)), [("old", TrackCall)], "oldest meeting first");
        r.extend(ready("retry", "2026-11-20T11:00:00-03:00", Class::User, &[TrackCall]));
        assert_eq!(started(&next(&r, &Busy::default(), None, &c)), [("retry", TrackCall)], "the user's request first");
        // the GPU holds the text model: its steps go before older Whisper steps of the same class
        let mut r = ready("old", "1", Class::AfterCall, &[TrackCall]);
        r.extend(ready("new", "2", Class::AfterCall, &[Notes]));
        let warm = Busy { loaded: vec![Model::Llm], ..Default::default() };
        assert_eq!(started(&next(&r, &warm, None, &c)), [("new", Notes)]);
        assert_eq!(started(&next(&r, &Busy::default(), None, &c)), [("old", TrackCall)]);
        // but not across classes
        r.extend(ready("user", "3", Class::User, &[TrackCall]));
        assert_eq!(started(&next(&r, &warm, None, &c)), [("user", TrackCall)]);
        // ties within a meeting follow graph order
        let r = ready("m", "1", Class::AfterCall, &[TrackYou, TrackCall]);
        assert_eq!(started(&next(&r, &Busy::default(), None, &c)), [("m", TrackCall)]);
    }
}

#[cfg(test)]
mod runner_tests {
    use super::*;
    use crate::model::StartInfo;
    use std::collections::HashSet;
    use std::sync::atomic::AtomicUsize;
    use Step::*;

    /// Steps that write `<step>.out` atomically at the end; some block until released (or
    /// cancelled), some fail once.
    #[derive(Default)]
    struct Fake {
        started: Mutex<Vec<(String, Step)>>,
        blocked: Mutex<HashSet<Step>>,
        fail_once: Mutex<HashSet<(String, Step)>>,
        skip: Mutex<HashSet<(String, Step)>>,
    }

    impl Executor for Fake {
        fn run(&self, store: &Store, _: &Config, id: &str, step: Step, ctx: &StepCtx) -> Result<Outcome> {
            self.started.lock().unwrap().push((id.into(), step));
            if self.fail_once.lock().unwrap().remove(&(id.to_string(), step)) {
                anyhow::bail!("an invented failure");
            }
            if self.skip.lock().unwrap().contains(&(id.to_string(), step)) {
                return Ok(Outcome::Skipped("an invented skip".into()));
            }
            while self.blocked.lock().unwrap().contains(&step) {
                anyhow::ensure!(!ctx.cancelled(), "cancelled");
                std::thread::sleep(Duration::from_millis(5));
            }
            anyhow::ensure!(!ctx.cancelled(), "cancelled");
            store.write_atomic(id, &format!("{}.out", step.id()), b"ok")?;
            Ok(Outcome::Done(None))
        }
    }

    struct Env {
        store: Store,
        root: std::path::PathBuf,
        fake: Arc<Fake>,
        events: Arc<Mutex<Vec<ProcessingEvent>>>,
    }

    impl Env {
        fn new(name: &str) -> Env {
            static N: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!("fofoca-sched-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let _ = std::fs::remove_dir_all(&root);
            Env { store: Store::new(&root).unwrap(), root, fake: Arc::default(), events: Arc::default() }
        }
        fn start(&self) -> Scheduler {
            let events = self.events.clone();
            Scheduler::start_with(self.store.clone(), Arc::new(Config::default), Arc::new(move |e| events.lock().unwrap().push(e)), self.fake.clone())
        }
        fn meeting(&self, graph: &[Step], at: &str) -> String {
            let id = self.store.create(&StartInfo::default()).unwrap().id;
            pipeline::queue_graph(&self.store, &id, graph, |m| m.finished = true).unwrap();
            self.store.update_meta(&id, |m| m.queued_at = Some(at.into())).unwrap();
            id
        }
        fn meta(&self, id: &str) -> crate::model::MeetingMeta {
            self.store.load(id).unwrap().meta
        }
        fn out(&self, id: &str, step: Step) -> bool {
            self.store.dir(id).join(format!("{}.out", step.id())).exists()
        }
        fn block(&self, steps: &[Step]) {
            self.fake.blocked.lock().unwrap().extend(steps);
        }
        fn release(&self) {
            self.fake.blocked.lock().unwrap().clear();
        }
        fn starts(&self, id: &str) -> Vec<Step> {
            self.fake.started.lock().unwrap().iter().filter(|(m, _)| m == id).map(|(_, s)| *s).collect()
        }
        fn state(&self, id: &str, step: Step) -> Option<StepStatus> {
            self.events.lock().unwrap().iter().rev().find(|e| e.meeting_id == id).and_then(|e| e.steps.iter().find(|s| s.id == step.id()).map(|s| s.state))
        }
    }

    impl Drop for Env {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// Wait for a condition the runner's threads bring about. The bound is generous: each step
    /// outcome is a `meta.json` rename under the store's process-wide lock, and on a busy disk
    /// one rename alone has taken seconds (ext4 flushes the data of a file renamed over another).
    fn until(what: &str, f: impl Fn() -> bool) {
        let t0 = Instant::now();
        while !f() {
            assert!(t0.elapsed() < Duration::from_secs(30), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    const GRAPH: [Step; 7] = [TrackCall, TrackYou, Merge, Diarize, Speakers, Notes, Retention];

    #[test]
    fn a_recording_cancels_gpu_and_diarization_and_they_rerun_after() {
        let env = Env::new("cancel");
        env.block(&[TrackCall, Diarize]);
        let s = env.start();
        let id = env.meeting(&GRAPH, "2026-11-20T10:00:00-03:00");
        s.enqueue(&id, Class::AfterCall).unwrap();
        until("both running", || env.state(&id, TrackCall) == Some(StepStatus::Running) && env.state(&id, Diarize) == Some(StepStatus::Running));

        let t0 = Instant::now();
        s.recording(true, &Config::default());
        assert!(s.wait_released(Duration::from_secs(3)), "cancelled within 3 s");
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert_eq!(env.state(&id, TrackCall), Some(StepStatus::Waiting));
        assert_eq!(env.state(&id, Diarize), Some(StepStatus::Waiting));
        assert!(!env.out(&id, TrackCall) && !env.out(&id, Diarize), "nothing partial is left");
        let q = env.meta(&id).queued;
        assert!(q.contains(&"track_call".to_string()) && q.contains(&"diarize".to_string()), "still queued");
        // nothing heavy starts again while recording
        env.release();
        std::thread::sleep(Duration::from_millis(150));
        let mut starts = env.starts(&id);
        starts.sort(); // the two started on different threads
        assert_eq!(starts, [TrackCall, Diarize]);

        s.recording(false, &Config::default());
        until("processed", || env.meta(&id).queued.is_empty());
        let m = env.meta(&id);
        assert!(m.processed);
        assert_eq!(env.starts(&id).iter().filter(|s| **s == TrackCall).count(), 2, "the call track ran again");
        assert!(GRAPH.iter().all(|s| env.out(&id, *s)));
        // The last outcome is on disk before the runner forgets the meeting.
        until("forgotten", || !s.is_pending(&id));
    }

    #[test]
    fn back_to_back_meetings_both_end_processed() {
        let env = Env::new("b2b");
        env.block(&[TrackCall]);
        let s = env.start();
        let first = env.meeting(&GRAPH, "2026-11-20T10:00:00-03:00");
        s.enqueue(&first, Class::AfterCall).unwrap();
        until("first running", || env.state(&first, TrackCall) == Some(StepStatus::Running));
        // the second recording starts while the first is being processed
        s.recording(true, &Config::default());
        // Only a sync point: the 3 s bound is the cancel test's, where both steps are blocked.
        // Here `diarize` may already be writing its outcome, which a busy disk can hold longer.
        assert!(s.wait_released(Duration::from_secs(30)));
        env.release();
        // ... and stops: its meeting is handed over, the slot is free
        let second = env.meeting(&GRAPH, "2026-11-20T11:00:00-03:00");
        s.recording(false, &Config::default());
        s.enqueue(&second, Class::AfterCall).unwrap();
        until("both processed", || env.meta(&first).queued.is_empty() && env.meta(&second).queued.is_empty());
        assert!(env.meta(&first).processed && env.meta(&second).processed);
        until("both forgotten", || s.pending_count() == 0);
        // the older meeting's GPU steps went first
        let order: Vec<(String, Step)> = env.fake.started.lock().unwrap().iter().filter(|(_, st)| *st == TrackCall).cloned().collect();
        assert_eq!(order.iter().map(|(m, _)| m.as_str()).collect::<Vec<_>>(), [first.as_str(), first.as_str(), second.as_str()]);
    }

    #[test]
    fn restart_runs_only_the_steps_still_queued() {
        let env = Env::new("restart");
        let id = env.meeting(&GRAPH, "2026-11-20T10:00:00-03:00");
        env.block(&[Speakers]);
        let s = env.start(); // a finished meeting with queued steps is picked up at start
        until("speakers running", || env.state(&id, Speakers) == Some(StepStatus::Running));
        drop(s); // the app quits mid-graph
        until("speakers abandoned", || env.starts(&id).contains(&Speakers));
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(env.meta(&id).queued, ["speakers", "notes", "retention"]);
        assert!(!env.out(&id, Speakers));
        env.release();
        env.fake.started.lock().unwrap().clear();

        // an unfinished meeting and one from before spec 028 are not picked up
        let live = env.store.create(&StartInfo::default()).unwrap().id;
        env.store.update_meta(&live, |m| m.queued = vec!["notes".into()]).unwrap();
        let old = env.store.create(&StartInfo::default()).unwrap().id;
        env.store.update_meta(&old, |m| m.finished = true).unwrap();

        let s = env.start(); // queues persisted work by itself
        until("processed", || env.meta(&id).queued.is_empty());
        assert_eq!(env.starts(&id), [Speakers, Notes, Retention]);
        assert!(env.meta(&id).processed);
        assert!(env.starts(&live).is_empty() && env.starts(&old).is_empty());
        assert!(!s.is_pending(&live));
    }

    /// #53 re-review S2: live transcript on, per-track transcript and speakers off. `notes` needs
    /// no step and runs at once, on the live text (no `merge` to wait for).
    #[test]
    fn notes_without_merge_or_speakers_run_on_the_live_text() {
        let env = Env::new("live-notes");
        let mut cfg = Config::default();
        (cfg.workflow.live_transcript, cfg.workflow.transcript_after, cfg.workflow.speakers_after) = (true, false, false);
        let graph = pipeline::after_call_graph(&cfg, true);
        assert_eq!(graph, [Notes, Retention]);
        let s = env.start();
        let id = env.meeting(&graph, "2026-11-20T10:00:00-03:00");
        s.enqueue(&id, Class::AfterCall).unwrap();
        until("processed", || env.meta(&id).queued.is_empty());
        assert_eq!(env.starts(&id), [Notes, Retention]);
        assert!(env.meta(&id).processed);
    }

    /// #53 re-review S5: a Retranscribe whose transcript has nothing new stops there. Speakers,
    /// notes and retention are not run, the earlier notes stay, and the meeting is let go.
    #[test]
    fn a_rerun_with_nothing_new_stops_after_merge() {
        let env = Env::new("rerun-stop");
        let id = env.store.create(&StartInfo::default()).unwrap().id;
        env.store.write_atomic(&id, "notes.out", b"earlier notes").unwrap();
        pipeline::queue_rerun(&env.store, &Config::default(), &id).unwrap();
        env.fake.skip.lock().unwrap().insert((id.clone(), Merge));
        let s = env.start();
        until("let go", || env.meta(&id).queued.is_empty() && !s.is_pending(&id));
        let starts = env.starts(&id);
        assert!(starts.contains(&Merge) && !starts.iter().any(|s| matches!(s, Speakers | Notes | Retention)), "{starts:?}");
        assert_eq!(env.state(&id, Notes), Some(StepStatus::Skipped));
        assert_eq!(std::fs::read(env.store.dir(&id).join("notes.out")).unwrap(), b"earlier notes");
        assert!(!env.meta(&id).processed);
    }

    /// #54 re-review S8: a re-run dropped by its `merge` lets the meeting go, whether its
    /// `diarize` had failed (retired, no Retry) or was still running (cancelled, never requeued,
    /// not even by a recording), and a restart runs nothing of it.
    #[test]
    fn a_dropped_rerun_retires_failed_and_running_steps() {
        // `diarize` failed before the skip.
        let env = Env::new("drop-failed");
        let id = env.store.create(&StartInfo::default()).unwrap().id;
        pipeline::queue_rerun(&env.store, &Config::default(), &id).unwrap();
        env.fake.fail_once.lock().unwrap().insert((id.clone(), Diarize));
        env.fake.skip.lock().unwrap().insert((id.clone(), Merge));
        env.block(&[TrackCall]);
        let s = env.start();
        until("diarize failed", || env.state(&id, Diarize) == Some(StepStatus::Failed));
        env.release();
        until("let go", || !s.is_pending(&id));
        assert_eq!(env.state(&id, Diarize), Some(StepStatus::Skipped));
        assert!(s.retry(&id, Diarize).is_err(), "nothing to retry");
        assert_eq!(env.starts(&id).iter().filter(|s| **s == Diarize).count(), 1);
        drop(s);

        // `diarize` still running at the skip; a recording starts and stops meanwhile.
        let env = Env::new("drop-running");
        let id = env.store.create(&StartInfo::default()).unwrap().id;
        pipeline::queue_rerun(&env.store, &Config::default(), &id).unwrap();
        env.fake.skip.lock().unwrap().insert((id.clone(), Merge));
        env.block(&[Diarize]);
        let s = env.start();
        until("merge skipped", || env.state(&id, Merge) == Some(StepStatus::Skipped));
        s.recording(true, &Config::default());
        until("let go", || !s.is_pending(&id));
        s.recording(false, &Config::default());
        env.release();
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(env.starts(&id).iter().filter(|s| **s == Diarize).count(), 1, "never run again");
        assert_eq!(env.state(&id, Diarize), Some(StepStatus::Skipped));
        let m = env.meta(&id);
        assert!(m.queued.is_empty() && !m.steps_done.iter().any(|s| s == "diarize") && !env.out(&id, Diarize));
        drop(s);

        // A restart finds nothing queued and runs nothing.
        env.fake.started.lock().unwrap().clear();
        let s = env.start();
        std::thread::sleep(Duration::from_millis(200));
        assert!(!s.is_pending(&id) && env.starts(&id).is_empty());
    }

    /// 028 review S4: Retranscribe on a recording a crash left unfinished is resumed after a
    /// restart, and ends finished and processed; an unfinished meeting nobody asked for is not.
    #[test]
    fn a_requested_recovery_resumes_after_a_restart() {
        let env = Env::new("recover");
        let id = env.store.create(&StartInfo::default()).unwrap().id; // cut short: never finished
        let other = env.store.create(&StartInfo::default()).unwrap().id;
        env.store.update_meta(&other, |m| m.queued = vec!["notes".into()]).unwrap();
        pipeline::queue_rerun(&env.store, &Config::default(), &id).unwrap();
        assert!(env.meta(&id).finished, "in the graph's write");
        let s = env.start(); // the app quit before anything ran; this is the next start
        until("processed", || env.meta(&id).queued.is_empty());
        let m = env.meta(&id);
        assert!(m.finished && m.processed);
        assert!(env.starts(&id).contains(&TrackCall));
        assert!(env.starts(&other).is_empty() && !s.is_pending(&other));
    }

    #[test]
    fn a_failed_step_holds_the_rest_and_retry_runs_it_first() {
        let env = Env::new("retry");
        let s = env.start();
        let a = env.meeting(&GRAPH, "2026-11-20T10:00:00-03:00");
        env.fake.fail_once.lock().unwrap().insert((a.clone(), Notes));
        s.enqueue(&a, Class::AfterCall).unwrap();
        assert!(s.enqueue(&a, Class::User).is_err(), "already queued");
        until("notes failed", || env.state(&a, Notes) == Some(StepStatus::Failed));
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(env.state(&a, Retention), Some(StepStatus::Waiting), "waits on the failed step");
        assert!(env.meta(&a).queued.contains(&"notes".to_string()), "a failed step stays queued");
        let failed = env.events.lock().unwrap().iter().rev().find(|e| e.meeting_id == a).unwrap().clone();
        assert!(failed.error.as_deref().unwrap().contains("invented failure"));
        assert!(s.retry(&a, Speakers).is_err(), "only a failed step is retried");

        // an older meeting's after-call GPU work is waiting behind a live recording
        let b = env.meeting(&GRAPH, "2026-11-20T09:00:00-03:00");
        s.recording(true, &Config::default());
        s.enqueue(&b, Class::AfterCall).unwrap();
        s.retry(&a, Notes).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        env.fake.started.lock().unwrap().clear();
        s.recording(false, &Config::default());
        until("both processed", || env.meta(&a).queued.is_empty() && env.meta(&b).queued.is_empty());
        let gpu: Vec<(String, Step)> = env.fake.started.lock().unwrap().iter().filter(|(_, st)| matches!(st, TrackCall | Notes)).cloned().collect();
        assert_eq!(gpu.first(), Some(&(a.clone(), Notes)), "the retry goes before the older meeting's GPU steps");
    }

    /// Spec 025 review (S5), on the scheduler: a second speakers run on a meeting, or a graph,
    /// must not overlap the first and write over its result.
    #[test]
    fn a_held_meeting_takes_no_second_run_and_no_graph_until_released() {
        let env = Env::new("hold");
        let s = env.start();
        let held = env.meeting(&[Retention], "2026-11-20T10:00:00-03:00");
        let hold = s.hold(&held).unwrap();
        assert!(s.is_pending(&held));
        assert_eq!(s.hold(&held).err().expect("a second run on a held meeting is refused").to_string(), BUSY);
        assert!(s.enqueue(&held, Class::User).is_err(), "no graph is queued for a held meeting");
        drop(hold);
        assert!(!s.is_pending(&held), "released when the run ends");

        env.block(&[Retention]);
        let busy = env.meeting(&[Retention], "2026-11-20T11:00:00-03:00");
        s.enqueue(&busy, Class::User).unwrap();
        assert!(s.hold(&busy).is_err(), "a meeting with steps can't be held");
        env.release();
        until("processed", || !s.is_pending(&busy));
        drop(s.hold(&busy).unwrap()); // and can be held again
    }

    #[test]
    fn events_serialize_for_the_ui() {
        let e = ProcessingEvent {
            meeting_id: "m".into(),
            steps: vec![StepView { id: "diarize".into(), state: StepStatus::Running, progress: 0.5, resource: "cpu".into(), message: None }],
            error: None,
        };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"meeting_id":"m","steps":[{"id":"diarize","state":"running","progress":0.5,"resource":"cpu"}]}"#);
    }
}
