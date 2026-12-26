//! A stand-in desktop, clock and record held in memory, for the tests. None of
//! it touches a screen, a keyboard or a mouse. The stand-in watch is in
//! `watch.rs`.

use super::desk::{Clock, Desk, Outcome, Record, Sign, StepRecord};
use super::gate::Cleared;
use super::types::*;
use super::watch::stand_in::FakeWatch;
use super::watch::Watch;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub struct FakeClock(Mutex<Instant>);

impl FakeClock {
    pub fn new() -> Arc<Self> {
        Arc::new(FakeClock(Mutex::new(Instant::now())))
    }
    pub fn advance(&self, by: Duration) {
        *self.0.lock().unwrap() += by;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        *self.0.lock().unwrap()
    }
}

#[derive(Debug, Default)]
pub struct Rows {
    pub written: Vec<StepRecord>,
    pub ended: Vec<(Uuid, Outcome)>,
    /// Writing a new row fails.
    pub broken: bool,
    /// Completing a row fails.
    pub broken_after: bool,
}

#[derive(Default)]
pub struct MemoryRecord(pub Mutex<Rows>);

impl Record for MemoryRecord {
    fn before(&self, step: &StepRecord) -> Result<(), ()> {
        let mut rows = self.0.lock().unwrap();
        if rows.broken {
            return Err(());
        }
        rows.written.push(step.clone());
        Ok(())
    }
    fn after(&self, id: Uuid, outcome: Outcome) -> Result<(), ()> {
        let mut rows = self.0.lock().unwrap();
        if rows.broken_after {
            return Err(());
        }
        rows.ended.push((id, outcome));
        Ok(())
    }
}

/// A sign held in memory: what it shows, whether it can still be seen, and
/// whether what it is given is painted yet.
#[derive(Default)]
pub struct FakeSign(Mutex<(Option<SignView>, bool, bool)>);

impl FakeSign {
    pub fn lose(&self) {
        self.0.lock().unwrap().1 = true;
    }
    /// From here on the sign stays up and paints nothing new, or paints again.
    pub fn not_painted(&self, behind: bool) {
        self.0.lock().unwrap().2 = behind;
    }
    pub fn shown(&self) -> Option<SignView> {
        self.0.lock().unwrap().0.clone()
    }
    pub fn status(&self) -> Option<String> {
        self.shown().map(|view| view.status)
    }
}

impl Sign for FakeSign {
    fn show(&self, view: &SignView) -> bool {
        let mut state = self.0.lock().unwrap();
        let painted = !state.1 && !state.2;
        if painted {
            state.0 = Some(view.clone());
        }
        painted
    }
    fn hide(&self) {
        self.0.lock().unwrap().0 = None;
    }
    fn up(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.0.is_some() && !state.1
    }
}

type Change = Box<dyn FnOnce(&mut World) + Send>;

#[derive(Default)]
pub struct World {
    pub windows: Vec<WindowRef>,
    pub elements: Vec<Element>,
    pub front: Option<u64>,
    /// The element a key would go to.
    pub focus: Option<Element>,
    /// A window lying over every point.
    pub cover: Option<u64>,
    pub silent: bool,
    pub front_refused: bool,
    /// A look returns every window, not only the programs asked for.
    pub look_all: bool,
    /// A look says it was cut off.
    pub cut: bool,
    /// Results the next acts report instead of doing them.
    pub results: VecDeque<Result<Done, DeskError>>,
    /// Every act handed to the desktop.
    pub acts: Vec<Step>,
    /// Happens between the gate's check and the act.
    pub before_act: Option<Change>,
    /// Happens once, when the window in front is next asked for.
    pub at_front: Option<Box<dyn FnOnce() + Send>>,
    /// The owner touches something between the gate's check and the act.
    pub touch_before_act: bool,
    /// Elements that exist once the element with this name was acted on.
    pub appears: Vec<(String, Element)>,
}

pub struct FakeDesk {
    pub world: Mutex<World>,
    watch: Arc<FakeWatch>,
}

impl FakeDesk {
    pub fn new(watch: Arc<FakeWatch>) -> Self {
        FakeDesk { world: Mutex::new(World::default()), watch }
    }
    pub fn change(&self, change: impl FnOnce(&mut World)) {
        change(&mut self.world.lock().unwrap());
    }
    pub fn acts(&self) -> Vec<Step> {
        self.world.lock().unwrap().acts.clone()
    }
}

fn top_at(world: &World, point: Point) -> Option<u64> {
    world.cover.or_else(|| world.elements.iter().find(|e| e.rect.centre() == point).map(|e| e.window))
}

impl Desk for FakeDesk {
    fn windows(&self) -> Vec<WindowRef> {
        self.world.lock().unwrap().windows.clone()
    }
    fn look(&self, apps: &[AppRef]) -> Result<Look, DeskError> {
        let world = self.world.lock().unwrap();
        let windows: Vec<WindowRef> =
            world.windows.iter().filter(|w| world.look_all || apps.contains(&w.app)).cloned().collect();
        let elements =
            world.elements.iter().filter(|e| windows.iter().any(|w| w.id == e.window)).cloned().collect();
        Ok(Look { number: 0, windows, elements, cut: world.cut })
    }
    fn fresh(&self, element: &Element) -> Result<Element, DeskError> {
        let world = self.world.lock().unwrap();
        world.elements.iter().find(|e| e.runtime_id == element.runtime_id).cloned().ok_or(DeskError::Gone)
    }
    fn top_at(&self, point: Point) -> Option<u64> {
        top_at(&self.world.lock().unwrap(), point)
    }
    fn front(&self) -> Option<u64> {
        let now = self.world.lock().unwrap().at_front.take();
        if let Some(happens) = now {
            happens();
        }
        self.world.lock().unwrap().front
    }
    fn focused(&self) -> Option<Element> {
        self.world.lock().unwrap().focus.clone()
    }
    fn answering(&self, _window: u64) -> bool {
        !self.world.lock().unwrap().silent
    }
    fn act(&self, cleared: Cleared) -> Result<Done, DeskError> {
        let mut world = self.world.lock().unwrap();
        if let Some(change) = world.before_act.take() {
            change(&mut world);
        }
        if world.touch_before_act {
            self.watch.owner_touches();
        }
        // Looks again at what was cleared, as a real desktop has to. Only
        // bringing a window to the front goes on while the owner's hand moves.
        if !self.watch.alive() {
            return Err(DeskError::NotSeen);
        }
        if self.watch.halted().is_some() && !matches!(cleared.step(), Step::Front { .. }) {
            return Err(DeskError::Changed);
        }
        let window = cleared.window().id;
        let Some(now) = world.windows.iter().find(|w| w.id == window) else { return Err(DeskError::Gone) };
        if now.app != cleared.window().app {
            return Err(DeskError::Changed);
        }
        if let Some(e) = cleared.element() {
            if !world.elements.contains(e) {
                return Err(DeskError::Changed);
            }
            if top_at(&world, e.rect.centre()) != Some(window) {
                return Err(DeskError::Covered);
            }
        }
        if let Some(result) = world.results.pop_front() {
            if result.is_ok() {
                world.acts.push(cleared.step().clone());
            }
            return result;
        }
        world.acts.push(cleared.step().clone());
        if matches!(cleared.step(), Step::Front { .. }) {
            if !world.front_refused {
                world.front = Some(window);
            }
            return Ok(Done::Front { came: !world.front_refused });
        }
        if let Some(name) = cleared.element().map(|e| e.name.clone()) {
            let (now, later): (Vec<_>, Vec<_>) = world.appears.drain(..).partition(|(n, _)| *n == name);
            world.appears = later;
            world.elements.extend(now.into_iter().map(|(_, e)| e));
        }
        Ok(Done::Did)
    }
}
