//! Processing queues tied to resources (spec 028). One queue per process (`asr`, `llm`,
//! `diarize`, `disk`); a step of a meeting's graph starts when all its inputs exist and its
//! resource is free. This module holds the pure planning ([`next`]): which ready steps start
//! now, given what's running, the live recording and the user's settings.

use crate::config::{Config, Device, Layout};
use crate::pipeline::Step;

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
            Step::Convert | Step::Merge | Step::Speakers | Step::Retention => Queue::Disk,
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
        Step::Retention => Need::Disk,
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
