//! A message budget per frame, with back-pressure (AUDIT FL2 (b)).
//!
//! The attacker it stops: an app that sends without pause. Its messages used to pile up in the shell without a
//! bound and were all handled before the next frame was drawn: frames starved and the shell's memory grew. Now
//! the frame loop reads an app's socket only while the frame's budget lasts, then stops watching it until the
//! next frame. What the app sends meanwhile waits in its own socket, where a full queue makes the app wait, not
//! the shell.

/// Messages of one sender the frame loop may still read in this frame.
pub struct Budget {
    per_frame: usize,
    left: usize,
}

impl Budget {
    pub fn new(per_frame: usize) -> Budget {
        Budget { per_frame, left: per_frame }
    }

    /// Spends one unit for a message about to be read; false when the frame's units are spent.
    pub fn take(&mut self) -> bool {
        match self.left.checked_sub(1) {
            Some(n) => {
                self.left = n;
                true
            }
            None => false,
        }
    }

    pub fn spent(&self) -> bool {
        self.left == 0
    }

    /// A new frame. True when the last one's budget was spent: the sender's socket is to be watched again.
    pub fn refill(&mut self) -> bool {
        let spent = self.spent();
        self.left = self.per_frame;
        spent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_more_than_the_budget_is_read_in_a_frame() {
        let mut b = Budget::new(3);
        // A sender that never pauses: the loop would read for ever.
        for frame in 0..4 {
            let read = (0..1000).take_while(|_| b.take()).count();
            assert_eq!(read, 3, "frame {frame}");
            assert!(b.spent());
            assert!(b.refill());
        }
        // A quiet sender: nothing to watch again.
        assert!(b.take());
        assert!(!b.refill());
    }
}
