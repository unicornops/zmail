//! Automatic replies on IMAP accounts (#138), through the account's
//! ManageSieve server (RFC 5804) and a Sieve `vacation` script (RFC 5230).

pub mod managesieve;
pub mod script;

#[cfg(test)]
mod managesieve_tests;
#[cfg(test)]
mod script_tests;
#[cfg(test)]
mod vacation_tests;
