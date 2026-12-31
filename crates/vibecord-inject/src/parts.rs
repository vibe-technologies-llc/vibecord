use std::{cell::RefCell, panic::Location};

thread_local! {
    static LOST: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub trait Part: Sized {
    fn is_found(&self) -> bool;

    #[track_caller]
    fn part(self, name: &str) -> Self {
        if !self.is_found() {
            let place = Location::caller();
            let file = place
                .file()
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(place.file());

            lose(format!("{name} ({file}:{})", place.line()));
        }

        self
    }
}

impl<T> Part for Option<T> {
    fn is_found(&self) -> bool {
        self.is_some()
    }
}

pub fn lose(missing: String) {
    LOST.with_borrow_mut(|lost| {
        if !lost.contains(&missing) {
            lost.push(missing);
        }
    });
}

pub fn lose_text(needle: &[u8]) {
    lose(format!("the text {:?}", String::from_utf8_lossy(needle)));
}

pub fn take_lost() -> Vec<String> {
    LOST.take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_part_is_named_once_with_its_place_until_taken() {
        let _ = take_lost();

        for _ in 0..2 {
            let _ = None::<u8>.part("a name only this test loses");
        }

        let found = Some(1).part("a name only this test finds");
        let lost = take_lost();

        assert_eq!(found, Some(1));
        assert_eq!(
            lost.iter()
                .filter(|part| part.starts_with("a name only this test"))
                .count(),
            1
        );
        assert!(lost.iter().any(|part| {
            part.starts_with("a name only this test loses (parts.rs:") && part.ends_with(')')
        }));
    }
}
