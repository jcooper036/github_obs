use super::*;
use crate::state::{QueueEntry, Stack};

fn pull(number: u64, head: &str, base: &str) -> Pull {
    Pull::read(&serde_json::json!({
        "number": number, "id": number.to_string(), "title": head,
        "headRefName": head, "baseRefName": base, "headRefOid": "abc",
        "isCrossRepository": false, "isDraft": false, "mergeable": "MERGEABLE",
        "reviewDecision": "APPROVED", "isMergeQueueEnabled": true,
        "statusCheckRollup": {"state": "SUCCESS"}
    }))
    .unwrap()
}

fn stack() -> Vec<Pull> {
    let mut pulls = vec![pull(7, "a", "main"), pull(8, "b", "a"), pull(9, "c", "b")];
    for (index, pr) in pulls.iter_mut().enumerate() {
        pr.integration.stack = Some(Stack {
            number: 21,
            size: 3,
            base_ref: "main".into(),
        });
        pr.integration.stack_position = Some(index as u32 + 1);
    }
    pulls
}

#[test]
fn an_ordinary_branch_dependency_blocks_either_merge_until_registered() {
    let mut pulls = [pull(7, "a", "main"), pull(8, "b", "a")];
    for p in &mut pulls {
        p.integration.merge_queue_enabled = false;
    }
    for p in &pulls {
        assert!(single(&pulls, p.number, "abc", p.target()).is_err());
    }
    assert!(stack_request(&pulls, &[8, 7], false).is_err());
    assert_eq!(stack_request(&pulls, &[7, 8], false).unwrap(), "stacks");
    pulls[1].integration.same_repo = false;
    assert!(stack_request(&pulls, &[7, 8], false).is_err());
}

#[test]
fn appending_by_member_checks_the_actual_top() {
    let mut pulls = stack();
    pulls.push(pull(10, "d", "b"));
    assert!(stack_request(&pulls, &[7, 10], true).is_err());
    pulls[3].integration.base_ref = "c".into();
    assert_eq!(
        stack_request(&pulls, &[7, 10], true).unwrap(),
        "stacks/21/add"
    );
}

#[test]
fn only_the_open_bottom_can_merge_individually_on_the_reviewed_base() {
    let mut pulls = stack();
    for p in &mut pulls {
        p.integration.merge_queue_enabled = false;
    }
    assert!(single(&pulls, 7, "abc", "main").is_ok());
    assert!(single(&pulls, 7, "abc", "release").is_err());
    assert!(single(&pulls, 7, "def", "main").is_err());
    assert!(single(&pulls, 8, "abc", "a").is_err());
    assert!(plan(&pulls, &[7], false).is_err());
}

#[test]
fn enqueue_collapses_overlapping_prefixes_and_checks_every_approval() {
    let mut pulls = stack();
    pulls.push(pull(4, "other", "main"));
    let ops = plan(&pulls, &[4, 7, 8, 7], false).unwrap();
    assert_eq!(
        ops.iter().map(|op| op.request.number).collect::<Vec<_>>(),
        [4, 8]
    );
    assert_eq!(ops[1].affected, [&pulls[0], &pulls[1]]);
    let mut moved = pulls.clone();
    moved[0].head_sha = "changed".into();
    assert_ne!(ops[1], plan(&moved, &[8], false).unwrap()[0]);
    pulls[0].approved = false;
    assert!(plan(&pulls, &[4, 8], false).is_err());
    pulls.remove(0);
    assert!(plan(&pulls, &[8], false).is_err());
}

#[test]
fn dequeue_preview_includes_queued_upper_layers_only() {
    let mut pulls = stack();
    for p in &mut pulls {
        p.integration.merge_queue_entry = Some(QueueEntry {
            position: p.integration.stack_position.unwrap(),
            state: "QUEUED".into(),
        });
    }
    let ops = plan(&pulls, &[9, 8], true).unwrap();
    assert_eq!(ops[0].request.number, 8);
    assert_eq!(ops[0].affected, [&pulls[1], &pulls[2]]);
    assert!(plan(&pulls, &[7], false).is_err());
}
