//! Self-reported cost, kept apart for "visible" and "paused".

use std::fmt;
use std::time::{Duration, Instant};

use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;

/// Processor cycles used by this process, counted at every thread switch.
/// `GetProcessTimes` only looks at timer ticks and misses most of our short frames.
fn cpu_cycles() -> u64 {
    let mut cycles = 0;
    let _ = unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut cycles) };
    cycles
}

/// The constant-rate counter in which Windows reports cycles.
fn time_stamp() -> u64 {
    // SAFETY: every x86-64 processor has this instruction.
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[derive(Clone, Copy, Default)]
pub struct Memory {
    /// Private working set in bytes, the "Memory" column of Task Manager.
    in_use: u64,
    /// Everything reserved, including pages that Windows has moved out of RAM.
    committed: u64,
}

impl Memory {
    pub fn in_use_mb(self) -> f64 {
        self.in_use as f64 / (1024.0 * 1024.0)
    }

    pub fn committed_mb(self) -> f64 {
        self.committed as f64 / (1024.0 * 1024.0)
    }
}

/// Needs Windows 10 22H2 or later; `None` on older versions.
pub fn memory() -> Option<Memory> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX2::default();
    let size = size_of_val(&m) as u32;
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut m).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
        .ok()?
    };
    Some(Memory {
        in_use: m.PrivateWorkingSetSize as u64,
        committed: m.PrivateUsage as u64,
    })
}

#[derive(Default)]
pub struct Phase {
    wall: Duration,
    /// Cycles used by us, and cycles that one core had available.
    cpu: u64,
    available: u64,
    frames: u64,
    gpu_ms: Vec<f32>,
    memory: Vec<Memory>,
}

impl fmt::Display for Phase {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let wall = self.wall.as_secs_f64().max(1e-9);
        let core = self.cpu as f64 / self.available.max(1) as f64 * 100.0;
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        write!(
            f,
            "{wall:.1} s, {} frames ({:.1} fps), CPU {core:.2}% of one core = {:.3}% of the PC",
            self.frames,
            self.frames as f64 / wall,
            core / cores
        )?;
        if let Some(last) = self.memory.last() {
            let mb = |b: u64| b as f64 / (1024.0 * 1024.0);
            let max = self.memory.iter().map(|m| m.in_use).max().unwrap_or(0);
            write!(
                f,
                ", memory {:.1} MB in use (peak {:.1}), {:.1} MB committed",
                mb(last.in_use),
                mb(max),
                mb(last.committed)
            )?;
        }
        if !self.gpu_ms.is_empty() {
            let mut v = self.gpu_ms.clone();
            v.sort_by(f32::total_cmp);
            let at = |p: f32| v[((v.len() - 1) as f32 * p) as usize];
            write!(
                f,
                ", GPU {:.3} ms median, {:.3} ms p95 ({} samples)",
                at(0.5),
                at(0.95),
                v.len()
            )?;
        }
        Ok(())
    }
}

/// Adds up cost per state. The caller reports frames; time and CPU are read here.
pub struct Recorder {
    pub visible: Phase,
    pub paused: Phase,
    is_paused: bool,
    wall: Instant,
    cpu: u64,
    stamp: u64,
}

impl Recorder {
    pub fn new(is_paused: bool) -> Self {
        Self {
            visible: Phase::default(),
            paused: Phase::default(),
            is_paused,
            wall: Instant::now(),
            cpu: cpu_cycles(),
            stamp: time_stamp(),
        }
    }

    /// Books everything since the last call to the current state, then changes state.
    pub fn update(&mut self, frames: u64, gpu_ms: Vec<f32>, is_paused: bool) {
        let (wall, cpu, stamp) = (Instant::now(), cpu_cycles(), time_stamp());
        let phase = if self.is_paused {
            &mut self.paused
        } else {
            &mut self.visible
        };
        phase.wall += wall - self.wall;
        phase.cpu += cpu.saturating_sub(self.cpu);
        phase.available += stamp.saturating_sub(self.stamp);
        phase.frames += frames;
        phase.gpu_ms.extend(gpu_ms);
        // One day at one sample per second is plenty for a report.
        if phase.memory.len() < 86_400 {
            phase.memory.extend(memory());
        }
        (self.wall, self.cpu, self.stamp) = (wall, cpu, stamp);
        self.is_paused = is_paused;
    }
}
