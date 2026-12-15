pub mod record;
pub mod sink;
pub mod site;
mod tally;
pub use linkme;
pub use record::{Hit, Outcomes, Read, Record, Writer, read};
pub use serde_json;
pub use site::{CATALOG, Catalog, Kind, Seen, Site, SiteRecord, catalog};
pub use tally::{Count, Tally};
pub fn __details<T: serde::Serialize + ?Sized>(d: &T) -> serde_json::Value {
    serde_json::to_value(d).unwrap_or(serde_json::Value::Null)
}
#[macro_export]
macro_rules! site {
    ($kind:ident, $message:literal) => {
        $crate::__site!($kind, $message, false)
    };
    ($kind:ident, $message:literal; shared) => {
        $crate::__site!($kind, $message, true)
    };
}
#[macro_export]
macro_rules! __site {
    ($kind:ident, $message:literal, $shared:expr) => {{
        const _: &str = $message;
        #[$crate::linkme::distributed_slice($crate::CATALOG)]
        #[linkme(crate =
            $crate::linkme)]
        static SITE: $crate::Site = $crate::Site {
            kind: $crate::Kind::$kind,
            message: $message,
            shared: $shared,
            file: ::core::file!(),
            line: ::core::line!(),
            column: ::core::column!(),
            module: ::core::module_path!(),
            seen: $crate::Seen::new(),
        };
        &SITE
    }};
}
#[macro_export]
macro_rules! __hit {
    ($kind:ident, $shared:expr, $cond:expr, $message:literal, $details:expr) => {{
        let holds: bool = $cond;
        let site: &'static $crate::Site = $crate::__site!($kind, $message, $shared);
        $crate::sink::hit(site, holds, || $crate::__details(&$details));
    }};
}
#[macro_export]
macro_rules! always {
    ($cond:expr, $message:literal $(; $shared:ident)?) => {
        $crate::always!($cond, $message, ::core::option::Option::< () >::None $(;
        $shared)?)
    };
    ($cond:expr, $message:literal, $details:expr) => {
        $crate::__hit!(Always, false, $cond, $message, $details)
    };
    ($cond:expr, $message:literal, $details:expr; shared) => {
        $crate::__hit!(Always, true, $cond, $message, $details)
    };
}
#[macro_export]
macro_rules! always_or_unreachable {
    ($cond:expr, $message:literal $(; $shared:ident)?) => {
        $crate::always_or_unreachable!($cond, $message, ::core::option::Option::< ()
        >::None $(; $shared)?)
    };
    ($cond:expr, $message:literal, $details:expr) => {
        $crate::__hit!(AlwaysOrUnreachable, false, $cond, $message, $details)
    };
    ($cond:expr, $message:literal, $details:expr; shared) => {
        $crate::__hit!(AlwaysOrUnreachable, true, $cond, $message, $details)
    };
}
#[macro_export]
macro_rules! sometimes {
    ($cond:expr, $message:literal $(; $shared:ident)?) => {
        $crate::sometimes!($cond, $message, ::core::option::Option::< () >::None $(;
        $shared)?)
    };
    ($cond:expr, $message:literal, $details:expr) => {
        $crate::__hit!(Sometimes, false, $cond, $message, $details)
    };
    ($cond:expr, $message:literal, $details:expr; shared) => {
        $crate::__hit!(Sometimes, true, $cond, $message, $details)
    };
}
#[macro_export]
macro_rules! reachable {
    ($message:literal $(; $shared:ident)?) => {
        $crate::reachable!($message, ::core::option::Option::< () >::None $(; $shared)?)
    };
    ($message:literal, $details:expr) => {
        $crate::__hit!(Reachable, false, true, $message, $details)
    };
    ($message:literal, $details:expr; shared) => {
        $crate::__hit!(Reachable, true, true, $message, $details)
    };
}
#[macro_export]
macro_rules! unreachable {
    ($message:literal $(; $shared:ident)?) => {
        $crate::unreachable!($message, ::core::option::Option::< () >::None $(;
        $shared)?)
    };
    ($message:literal, $details:expr) => {
        $crate::__hit!(Unreachable, false, true, $message, $details)
    };
    ($message:literal, $details:expr; shared) => {
        $crate::__hit!(Unreachable, true, true, $message, $details)
    };
}
