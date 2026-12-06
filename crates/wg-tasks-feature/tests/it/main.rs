//! The CLI's `--agent` and `WORKGRAPH_AGENT` acting identity (WG-4232): a claim and the report on
//! it must come from the same actor, and the refusal of another actor names the holder and the
//! remedy.

mod agent_actor;
mod child_limit;
mod group_convert;
mod group_tasks;
mod intake_ready;
mod proposed_ready;
mod result_unclaimed;
mod task_parent;
mod update_criteria;
