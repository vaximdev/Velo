//! The backend of a build without Tracy. [`Span`] and [`Row`] cannot be made, which is what lets the
//! compiler remove the code that uses them.

use std::fmt::Arguments;

pub struct Location;

pub enum Span {}

pub enum Row {}

#[inline(always)]
pub fn connected() -> bool {
    false
}

#[inline(always)]
pub fn fine() -> bool {
    false
}

pub fn wait_for_profiler() {}

#[inline(always)]
pub fn frame_mark() {}

pub fn message(_: Arguments<'_>) {}

#[inline(always)]
pub fn thread_name(_: &str) {}

#[inline(always)]
pub fn title_thread_name(_: &str) {}

impl Span {
    #[inline(always)]
    pub fn at(_: &'static Location) -> Option<Self> {
        None
    }

    #[inline(always)]
    pub fn named(_: &str) -> Option<Self> {
        None
    }

    #[inline(always)]
    pub fn text(&self, _: Arguments<'_>) {
        match *self {}
    }

    #[inline(always)]
    pub fn value(&self, _: u64) {
        match *self {}
    }
}

impl Row {
    pub fn new(_: &str, _: i64, _: f32) -> Option<Self> {
        None
    }

    #[inline(always)]
    pub fn sync(&self, _: i64) {
        match *self {}
    }

    #[inline(always)]
    pub fn begin(&self, _: &str, _: i64) {
        match *self {}
    }

    #[inline(always)]
    pub fn end(&self, _: i64) {
        match *self {}
    }
}

#[doc(hidden)]
#[macro_export]
macro_rules! __location {
    ($name:literal) => {
        &$crate::__LOCATION
    };
}

#[doc(hidden)]
#[macro_export]
macro_rules! __frame_mark_named {
    ($name:literal) => {};
}

#[doc(hidden)]
#[macro_export]
macro_rules! __plot {
    ($name:literal, $value:expr) => {
        let _: f64 = $value;
    };
}
