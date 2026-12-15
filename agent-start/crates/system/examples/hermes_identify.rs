//! Read-only check of the Hermes link against a running Hermes: asks its control pipe `identify` (which changes
//! nothing in Hermes) and prints the verdict. No ticket is asked for and no socket is opened.
//!
//!     cargo run -p agent-start-system --example hermes_identify

fn main() {
    match agent_start_system::hermes_link::identify_only() {
        Ok(ep) => println!("ready: profile {:?}, gateway on {}", ep.profile_id, ep.authority()),
        Err(why) => println!("not reachable: {}", why.words()),
    }
}
