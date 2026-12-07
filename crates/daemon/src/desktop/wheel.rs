/// One history row per wheel detent. Keep partial deltas from precision wheels
/// and touchpads instead of dropping them.
#[derive(Default)]
pub(super) struct QuickWheel {
    remainder: i32,
}

impl QuickWheel {
    pub fn scroll_rows(&mut self, delta: i16) -> isize {
        const DETENT: i32 = 120;
        self.remainder += i32::from(delta);
        let whole = self.remainder / DETENT;
        self.remainder %= DETENT;
        -(whole as isize)
    }

    pub fn reset(&mut self) {
        self.remainder = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fine_wheel_deltas_accumulate_and_keep_direction() {
        let mut wheel = QuickWheel::default();
        assert_eq!(wheel.scroll_rows(-120), 1);
        assert_eq!(wheel.scroll_rows(-40), 0);
        assert_eq!(wheel.scroll_rows(-80), 1);
        assert_eq!(wheel.scroll_rows(240), -2);
        assert_eq!(wheel.scroll_rows(45), 0);
        assert_eq!(wheel.scroll_rows(-45), 0);
        assert_eq!(wheel.scroll_rows(90), 0);
        wheel.reset();
        assert_eq!(wheel.scroll_rows(30), 0);
    }
}
