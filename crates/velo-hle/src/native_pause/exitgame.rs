use super::offsets::EXIT_GAME;
use crate::modules::lifecycle;
use crate::scriptevents;
use std::env;

fn wanted(value: Option<&str>) -> bool {
    !value.is_some_and(|this_value| this_value.trim() == "0")
}

fn takes(digest: u32) -> bool {
    digest == EXIT_GAME
}

fn received(digest: u32) -> bool {
    dispatch(digest, || {
        lifecycle::end_title("Exit Game in the pause menu", Box::new(|| {}))
    })
}

fn dispatch(digest: u32, end_title: impl FnOnce()) -> bool {
    if !takes(digest) {
        return false;
    }
    tracing::info!(
        "pause menu: Exit Game chosen; ending the title as its window's close button does"
    );
    end_title();
    true
}

pub(super) fn enabled() -> bool {
    wanted(env::var("VELO_EXIT_GAME").ok().as_deref())
}

pub(super) fn install() -> Result<(), &'static str> {
    scriptevents::register(received)?;
    tracing::info!(
        "pause menu: Exit Game ends the title (VELO_EXIT_GAME=0 leaves it to the title)"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn velo_exit_game_0_leaves_the_title_alone() {
        assert!(!wanted(Some("0")));
        assert!(!wanted(Some(" 0 ")));
        assert!(wanted(None));
        assert!(wanted(Some("1")));
        assert!(wanted(Some("")));
    }

    #[test]
    fn confirmed_exit_invokes_the_title_shutdown_once() {
        let mut ended = 0;
        assert!(dispatch(EXIT_GAME, || ended += 1));
        assert!(!dispatch(EXIT_GAME ^ 1, || ended += 1));
        assert_eq!(ended, 1);
    }

    #[test]
    fn every_other_event_reaches_the_title() {
        assert!(takes(EXIT_GAME));
        for digest in [
            0,
            1,
            EXIT_GAME - 1,
            EXIT_GAME + 1,
            EXIT_GAME ^ 0x8000_0000,
            u32::MAX,
        ] {
            assert!(!takes(digest), "took {digest:#x}");
            assert!(!received(digest), "received {digest:#x}");
        }
    }
}
