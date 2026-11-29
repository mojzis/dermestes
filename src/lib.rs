//! dermestes — finds Python and Kotlin abstractions that have not earned their keep.
//!
//! The binary is a thin shell over [`cli`]. [`guide`] serves the agent-facing
//! pages from `docs/src/guide/`. A run goes [`config`] → [`discovery`] →
//! [`index`] (with [`calls`], or [`kotlin`] for a `.kt` file) → [`one_impl`], [`const_param`], [`pass_through`]
//! and [`dead_code`] (through [`resolve`] and [`callers`]), then, in diff mode, again on the base side [`git`] rebuilds.
//! This library exists so tests can reach the modules; it is not a public API.

pub mod callers;
pub mod calls;
pub mod cli;
pub mod config;
pub mod const_param;
pub mod dead_code;
pub mod discovery;
pub mod git;
pub mod guide;
pub mod index;
pub mod kotlin;
pub mod one_impl;
pub mod pass_through;
pub mod resolve;
