//! The switch of a mutant (#12, #15): `bosun_mutant::mutant!("mutant_<name>")` is `true` in a
//! build made with the variable `BOSUN_MUTANT_mutant_<name>` set in the environment (to any
//! value), and `false` in every other.
//!
//! The switch is a build-time environment variable, not a cfg. A cfg reaches rustc through
//! `RUSTFLAGS`, which applies to every crate cargo compiles, dependencies included, and a changed
//! `RUSTFLAGS` rebuilds them all: every mutant used to build the whole dependency graph from
//! nothing, in a target directory of its own. The [`mutant!`] macro expands, in the crate that
//! calls it, to an `option_env!("BOSUN_MUTANT_<name>")` read. rustc records the read in that
//! crate's dep-info, and cargo rebuilds a crate when a variable its dep-info names has changed:
//! so setting the variable rebuilds exactly the crates that switch that mutant, and those that
//! depend on them; the dependencies of the workspace, which read no such variable, are built
//! once for every mutant. One variable per mutant, not one variable naming the mutant: with a
//! single `BOSUN_MUTANT=<name>` every crate with any switch would read it and rebuild for every
//! mutant (#298 measured `bosund`'s mutant build at 2.2 times faster that way, against more
//! than that per variable).
//!
//! The value is read at compile time only: a program built without the variable never sees a
//! mutant, whatever its environment at run time. The switch is a constant (as `cfg!` was), so
//! it can choose a `const` too. Never a cargo feature, so `--all-features` cannot switch a
//! mutant on.

/// The prefix of a mutant's variable: `BOSUN_MUTANT_mutant_<name>` switches `mutant_<name>` on.
/// [`mutant!`] spells it out, since `concat!` takes only literals.
pub const PREFIX: &str = "BOSUN_MUTANT_";

/// `true` when the crate that expands it is built with the variable `BOSUN_MUTANT_<$name>`
/// set.
#[macro_export]
macro_rules! mutant {
    ($name:literal) => {
        ::core::option_env!(::core::concat!("BOSUN_MUTANT_", $name)).is_some()
    };
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_switch_is_a_constant_and_off_without_its_variable() {
        // Evaluated at compile time: a switch that were not a constant would not build. Not of
        // the form `mutant_<name>`, so the registry's scan of the sources skips it.
        const { assert!(!crate::mutant!("never_a_mutant")) };
    }
}
