//! What the watch remembers of the owner's mouse and keyboard: a few numbers
//! and yes-or-no marks, plain code without anything of one system. An event says
//! that a key went down, never which one.

/// How far the pointer may move, in pixels, before it counts as the owner's.
pub const STILL_PIXELS: u32 = 3;
/// A hot key counts only this long after a key went down on a keyboard.
pub const HOT_KEY_COUNTS_MS: u64 = 500;
/// A hot key counts only if no program typed a key this shortly before.
pub const TYPED_BY_A_PROGRAM_MS: u64 = 2_000;
/// A click counts only this long after the button came up.
pub const CLICK_COUNTS_MS: u64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum What {
    KeyDown,
    KeyUp,
    ButtonDown { x: i32, y: i32 },
    ButtonUp { x: i32, y: i32 },
    /// The pointer is here now.
    Move { x: i32, y: i32 },
    Wheel,
    /// A finger or a pen on the screen.
    Touch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    /// It carries the tag of this session: TOOL sent it.
    pub ours: bool,
    /// The system says a program sent it.
    pub injected: bool,
    pub what: What,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// The owner's input was seen since the mark was last cleared.
    owner_input: bool,
    /// There has been owner input at all, and when the last was.
    touched: bool,
    touched_ms: u64,
    /// A program typed a key, TOOL's own among them, and when it last did.
    typed_by_program: bool,
    typed_by_program_ms: u64,
    /// The last key that went down came from a keyboard, and when.
    last_key_real: bool,
    last_key_ms: u64,
    /// A key from a keyboard went down and none has come up since.
    down: bool,
    /// That key was used up while down: until a key comes up, what follows is
    /// it repeating.
    held: bool,
    /// How many of TOOL's own events were seen.
    ours_seen: u64,
    /// The mouse button that last went down on a real mouse, and where.
    pressed: bool,
    press_x: i32,
    press_y: i32,
    press_ms: u64,
    /// It came up again on a real mouse, where and when.
    released: bool,
    release_x: i32,
    release_y: i32,
    release_ms: u64,
    /// How far the pointer moved since the mark was last cleared.
    moved: u32,
    /// Where the pointer last was, once any event has said.
    pointed: bool,
    last_x: i32,
    last_y: i32,
}

// A key that proves an answer is younger than any key a program typed that the
// rule still looks at.
const _: () = assert!(HOT_KEY_COUNTS_MS <= TYPED_BY_A_PROGRAM_MS);

impl Memory {
    /// Note where the pointer is, and say how far that is from where it was.
    /// The first place is no distance.
    fn point(&mut self, x: i32, y: i32) -> u32 {
        let step = x.abs_diff(self.last_x).saturating_add(y.abs_diff(self.last_y));
        let step = if self.pointed { step } else { 0 };
        (self.pointed, self.last_x, self.last_y) = (true, x, y);
        step
    }

    /// Take in one event seen at `now`, in milliseconds. `true` if it counted
    /// as the owner's.
    pub fn take_in(&mut self, event: Event, now: u64) -> bool {
        // TOOL's own events move the pointer too.
        let step = match event.what {
            What::Move { x, y } | What::ButtonDown { x, y } | What::ButtonUp { x, y } => self.point(x, y),
            _ => 0,
        };
        if event.ours {
            // TOOL's own input is not the owner's, and proves nothing.
            self.ours_seen = self.ours_seen.saturating_add(1);
            match event.what {
                What::KeyDown => self.key_down(true, now),
                What::ButtonDown { .. } | What::ButtonUp { .. } | What::Touch => self.forget_click(),
                _ => {}
            }
            return false;
        }
        let counts = match event.what {
            What::KeyDown => {
                self.key_down(event.injected, now);
                true
            }
            What::KeyUp => {
                if !event.injected {
                    (self.down, self.held) = (false, false);
                }
                false
            }
            What::ButtonDown { x, y } => {
                self.forget_click();
                if !event.injected {
                    self.pressed = true;
                    self.press_x = x;
                    self.press_y = y;
                    self.press_ms = now;
                }
                true
            }
            What::ButtonUp { x, y } => {
                if event.injected {
                    self.forget_click();
                } else {
                    self.released = self.pressed;
                    self.release_x = x;
                    self.release_y = y;
                    self.release_ms = now;
                }
                false
            }
            What::Move { .. } => {
                self.moved = self.moved.saturating_add(step);
                self.moved > STILL_PIXELS
            }
            What::Wheel => true,
            What::Touch => {
                self.forget_click();
                self.last_key_real = false;
                true
            }
        };
        if counts {
            self.owner_input = true;
            self.touched = true;
            self.touched_ms = now;
        }
        counts
    }

    fn key_down(&mut self, by_program: bool, now: u64) {
        if !by_program {
            // A key that repeats is not a new press.
            if self.held {
                return;
            }
            self.down = true;
        }
        self.last_key_real = !by_program;
        self.last_key_ms = now;
        if by_program {
            self.typed_by_program = true;
            self.typed_by_program_ms = now;
        }
    }

    /// The last key-down proves nothing from here on, nor does it by repeating.
    pub fn use_key(&mut self) {
        self.last_key_real = false;
        self.held = self.down;
    }

    /// When the last key went down.
    pub fn key_ms(&self) -> u64 {
        self.last_key_ms
    }

    /// When the mouse button last went down.
    pub fn press_ms(&self) -> u64 {
        self.press_ms
    }

    /// The last click proves nothing from here on.
    pub fn forget_click(&mut self) {
        self.pressed = false;
        self.released = false;
    }

    pub fn owner_input(&self) -> bool {
        self.owner_input
    }

    pub fn clear(&mut self) {
        self.owner_input = false;
        self.moved = 0;
    }

    /// Milliseconds since the owner last touched anything.
    pub fn quiet_ms(&self, now: u64) -> u64 {
        if self.touched {
            now.saturating_sub(self.touched_ms)
        } else {
            u64::MAX
        }
    }

    pub fn ours_seen(&self) -> u64 {
        self.ours_seen
    }

    /// Whether a hot key arriving now was pressed on a keyboard.
    pub fn key_was_real(&self, now: u64) -> bool {
        let just_now = now.saturating_sub(self.last_key_ms) < HOT_KEY_COUNTS_MS;
        let program_typed = self.typed_by_program && now.saturating_sub(self.typed_by_program_ms) < TYPED_BY_A_PROGRAM_MS;
        self.last_key_real && just_now && !program_typed
    }

    /// Whether a real mouse button just went down and up inside the rectangle.
    pub fn clicked(&self, left: i32, top: i32, right: i32, bottom: i32, now: u64) -> bool {
        let inside = |x: i32, y: i32| (left..right).contains(&x) && (top..bottom).contains(&y);
        self.pressed
            && self.released
            && now.saturating_sub(self.release_ms) < CLICK_COUNTS_MS
            && inside(self.press_x, self.press_y)
            && inside(self.release_x, self.release_y)
    }
}
