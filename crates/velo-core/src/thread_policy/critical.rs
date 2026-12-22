//! The two threads every frame waits for: the one that runs the render phases and the one that
//! submits to the GPU.
//!
//! The title decides which threads those are, and may change its mind. So each role has an owner,
//! and a thread that loses its role gets back the priority and the CPU sets it had.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::System::Threading::{GetCurrentThreadId, THREAD_PRIORITY_ABOVE_NORMAL};

use super::place::{Selection, machine};
use super::sys::{self, Thread};
use super::{HybridTier, Mode, PlacementOutcome, effective_mode, lock, mode};

/// The time between two looks at the CPU sets of an owner, and between two attempts to restore one.
const PAUSE: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug)]
enum Role {
    Phases,
    Render,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Self::Phases => "PHASES",
            Self::Render => "RENDER",
        }
    }

    /// Selects the CPU sets of the role for this thread.
    fn select(self, ours: Option<&Selection>) -> Result<Selection, PlacementOutcome> {
        let machine = machine()?;
        let unsupported = PlacementOutcome::Unsupported;
        let chosen_plan = machine.plan.as_ref().ok_or(unsupported)?;
        let (lps, parked_too) = if mode() == Mode::HybridAuto {
            let topology = machine.hybrid().ok_or(unsupported)?;
            (topology.tier_mask(HybridTier::TierA), true)
        } else {
            let lps = match self {
                Self::Phases => chosen_plan.phases,
                Self::Render => chosen_plan.render,
            };
            (lps, false)
        };
        machine.select(sys::current_thread(), lps, self.name(), ours, parked_too)
    }
}

struct Owner {
    thread: Thread,
    id: u32,
    /// The priority it had, if that was raised.
    priority: Option<i32>,
    selection: Option<Selection>,
    look_again_at: Instant,
    restore_again_at: Option<Instant>,
}

impl Owner {
    /// Makes this thread the owner of a role.
    fn new(identifier: u32, role: Role, select: bool) -> Option<Self> {
        let current_time = Instant::now();
        let thread = Thread::current()?;
        Some(Self {
            id: identifier,
            priority: sys::raise_priority(thread.handle(), THREAD_PRIORITY_ABOVE_NORMAL),
            selection: select.then(|| role.select(None).ok()).flatten(),
            thread,
            look_again_at: current_time + PAUSE,
            restore_again_at: None,
        })
    }

    fn is(&self, identifier: u32) -> bool {
        // Windows may give the ID of a thread that has ended to a new one.
        self.id == identifier && !self.thread.has_ended()
    }

    /// Selects the CPU sets of the role again, since what is parked and allowed changes.
    fn look_again(&mut self, role: Role) {
        let current_time = Instant::now();
        if current_time < self.look_again_at {
            return;
        }
        self.look_again_at = current_time + PAUSE;
        match role.select(self.selection.as_ref()) {
            Ok(selection) => self.selection = Some(selection),
            // Rather none than one that no longer fits.
            Err(_) => {
                let thread = sys::current_thread();
                self.selection.take_if(|selection| selection.undo(thread));
            }
        }
    }

    /// Gives the thread back what it had. False if that failed and has to be tried again.
    fn restore(&mut self) -> bool {
        if self.thread.has_ended() {
            return true;
        }
        if self
            .restore_again_at
            .is_some_and(|location| Instant::now() < location)
        {
            return false;
        }
        let thread = self.thread.handle();
        let failed = if self
            .selection
            .as_ref()
            .is_some_and(|ours| !ours.undo(thread))
        {
            "thread policy: could not restore critical CPU sets"
        } else {
            self.selection = None;
            let raised = THREAD_PRIORITY_ABOVE_NORMAL;
            match self.priority {
                Some(earlier) if !sys::lower_priority(thread, raised, earlier) => {
                    "thread policy: could not restore critical thread priority"
                }
                _ => return true,
            }
        };
        self.restore_again_at = Some(Instant::now() + PAUSE);
        tracing::warn!("{failed}");
        false
    }
}

/// Makes this thread the owner of `role`, unless the last owner cannot be restored yet.
fn claim(holder: &mut Option<Owner>, identifier: u32, role: Role, select: bool) {
    if let Some(holder) = holder.as_mut().filter(|holder| holder.is(identifier)) {
        if select {
            holder.look_again(role);
        }
    } else if release(holder) {
        *holder = Owner::new(identifier, role, select);
    }
}

fn release(holder: &mut Option<Owner>) -> bool {
    let restored = holder.as_mut().is_none_or(Owner::restore);
    if restored {
        *holder = None;
    }
    restored
}

struct Owners {
    phases: Option<Owner>,
    render: Option<Owner>,
    /// The owner of the phases is in them right now, and keeps the role until it leaves.
    in_phases: bool,
}

static OWNERS: Mutex<Owners> = Mutex::new(Owners {
    phases: None,
    render: None,
    in_phases: false,
});

fn this_thread() -> u32 {
    // SAFETY: takes nothing and cannot fail.
    unsafe { GetCurrentThreadId() }
}

impl Owners {
    fn enter_phases(&mut self, identifier: u32, select: bool) {
        if self.in_phases
            && self
                .phases
                .as_ref()
                .is_some_and(|holder| !holder.thread.has_ended())
        {
            return;
        }
        self.in_phases = false;
        if self
            .render
            .as_ref()
            .is_some_and(|holder| holder.is(identifier))
        {
            // The thread takes what it had before along to its new role.
            if !release(&mut self.phases) {
                return;
            }
            self.phases = self.render.take();
            if let Some(holder) = &mut self.phases {
                holder.look_again_at = Instant::now();
            }
        }
        claim(&mut self.phases, identifier, Role::Phases, select);
        self.in_phases = self
            .phases
            .as_ref()
            .is_some_and(|holder| holder.is(identifier));
    }

    fn exit_phases(&mut self, identifier: u32) {
        if self
            .phases
            .as_ref()
            .is_some_and(|holder| holder.id == identifier)
        {
            self.in_phases = false;
        }
    }

    fn enter_render(&mut self, identifier: u32, select: bool) {
        if self
            .phases
            .as_ref()
            .is_some_and(|holder| holder.is(identifier))
        {
            // One thread does both, and the phases matter more.
            release(&mut self.render);
        } else {
            claim(&mut self.render, identifier, Role::Render, select);
        }
    }
}

fn with_owners(change: impl FnOnce(&mut Owners, u32, bool)) {
    let chosen_mode = effective_mode();
    if chosen_mode != Mode::Off {
        change(&mut lock(&OWNERS), this_thread(), chosen_mode == Mode::Full);
    }
}

pub(crate) fn enter_critical_phases_thread() {
    with_owners(Owners::enter_phases);
}

pub(crate) fn exit_critical_phases_thread() {
    with_owners(|owners, identifier, _| owners.exit_phases(identifier));
}

pub(crate) fn enter_critical_render_thread() {
    with_owners(Owners::enter_render);
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::thread::Scope;

    use windows_sys::Win32::System::Threading::{GetThreadPriority, THREAD_PRIORITY_NORMAL};

    use super::*;

    type Step<'a> = Box<dyn FnOnce(u32) + Send + 'a>;

    /// A thread at normal priority that does what it is sent and answers with its priority.
    struct Worker<'a> {
        steps: Sender<Step<'a>>,
        priorities: Receiver<i32>,
    }

    impl<'a> Worker<'a> {
        fn new<'scope>(scope: &'scope Scope<'scope, 'a>) -> Self {
            let (steps, todo) = channel::<Step<'a>>();
            let (answers, priorities) = channel();
            scope.spawn(move || {
                assert!(sys::set_priority(
                    sys::current_thread(),
                    THREAD_PRIORITY_NORMAL
                ));
                for step in todo {
                    step(this_thread());
                    // SAFETY: the handle stands for this thread.
                    let priority = unsafe { GetThreadPriority(sys::current_thread()) };
                    answers.send(priority).unwrap();
                }
            });
            Self { steps, priorities }
        }

        fn run(&self, step: impl FnOnce(u32) + Send + 'a) -> i32 {
            self.steps.send(Box::new(step)).unwrap();
            self.priorities.recv().unwrap()
        }
    }

    fn owners() -> Mutex<Owners> {
        Mutex::new(Owners {
            phases: None,
            render: None,
            in_phases: false,
        })
    }

    #[test]
    fn a_role_passes_from_thread_to_thread() {
        let owners = owners();
        std::thread::scope(|scope| {
            let (first, second) = (Worker::new(scope), Worker::new(scope));
            let submit = |identifier| lock(&owners).enter_render(identifier, false);
            assert_eq!(first.run(submit), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(second.run(submit), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(first.run(|_| ()), THREAD_PRIORITY_NORMAL);
            assert!(release(&mut lock(&owners).render));
            assert_eq!(second.run(|_| ()), THREAD_PRIORITY_NORMAL);
        });
    }

    #[test]
    fn the_phases_keep_their_owner_until_it_leaves() {
        let owners = owners();
        std::thread::scope(|scope| {
            let (first, second) = (Worker::new(scope), Worker::new(scope));
            let enter = |identifier| lock(&owners).enter_phases(identifier, false);
            let exit = |identifier| lock(&owners).exit_phases(identifier);
            assert_eq!(first.run(enter), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(second.run(enter), THREAD_PRIORITY_NORMAL);
            second.run(exit);
            assert!(lock(&owners).in_phases, "only the owner leaves");
            assert_eq!(
                first.run(exit),
                THREAD_PRIORITY_ABOVE_NORMAL,
                "until another comes"
            );
            assert_eq!(second.run(enter), THREAD_PRIORITY_ABOVE_NORMAL);
            assert_eq!(first.run(|_| ()), THREAD_PRIORITY_NORMAL);
        });
    }

    #[test]
    fn a_thread_with_both_roles_has_that_of_the_phases() {
        let owners = owners();
        std::thread::scope(|scope| {
            let (both, another) = (Worker::new(scope), Worker::new(scope));
            both.run(|identifier| lock(&owners).enter_render(identifier, false));
            both.run(|identifier| lock(&owners).enter_phases(identifier, false));
            assert!(lock(&owners).render.is_none());
            another.run(|identifier| lock(&owners).enter_render(identifier, false));
            assert!(lock(&owners).render.is_some());
            // It submits after all, so the other thread is not needed.
            both.run(|identifier| lock(&owners).enter_render(identifier, false));
            assert!(lock(&owners).render.is_none());
            assert_eq!(another.run(|_| ()), THREAD_PRIORITY_NORMAL);
            // It still knows its first priority.
            assert!(release(&mut lock(&owners).phases));
            assert_eq!(both.run(|_| ()), THREAD_PRIORITY_NORMAL);
        });
    }

    #[test]
    fn a_thread_that_ended_owns_nothing() {
        let owners = owners();
        let enter = || lock(&owners).enter_phases(this_thread(), false);
        std::thread::scope(|scope| {
            scope.spawn(enter).join().unwrap();
            scope.spawn(enter).join().unwrap();
        });
        assert!(lock(&owners).phases.is_some());
        assert!(release(&mut lock(&owners).phases));
    }
}
