use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};

use crate::state::{Group, Mergeable, Pr, Repo, Review, Rollup, State, Trunk, Usage};

use super::model::{Item, Model};

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap()
}

pub fn pr(number: u64, group: Group) -> Pr {
    Pr {
        number,
        title: format!("Change {number}"),
        author: "alice".to_string(),
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        head_ref: format!("change-{number}"),
        head_sha: "0123456789abcdef".to_string(),
        is_draft: false,
        mergeable: Mergeable::Mergeable,
        review: Review::Required,
        rollup: Rollup::Success,
        group,
        queued: false,
        integration: Default::default(),
    }
}

pub fn repo(slug: &str, rollup: Rollup, prs: Vec<Pr>) -> Repo {
    let name = slug.rsplit('/').next().unwrap();
    Repo {
        slug: slug.to_string(),
        path: PathBuf::from("/src").join(name),
        trunk: Trunk {
            branch: "main".to_string(),
            sha: "1a2b3c4d5e6f7a8b".to_string(),
            rollup,
        },
        issues_open: 12,
        prs_open: u32::try_from(prs.len()).unwrap(),
        prs,
    }
}

pub fn state(repos: Vec<Repo>) -> State {
    State {
        viewer: "alice".to_string(),
        fetched_at: now(),
        checked_at: now(),
        repos,
        usage: Usage {
            graphql_points_last_hour: 20,
            rest_requests_last_hour: 30,
            hourly_budget: 250,
            throttled: false,
        },
    }
}

pub fn two_repos() -> State {
    let mut draft = pr(7, Group::Mine);
    draft.is_draft = true;
    let mut building = pr(5, Group::Mine);
    building.rollup = Rollup::Pending;
    building.queued = true;
    let mut blocked = pr(9, Group::RevReq);
    blocked.review = Review::ChangesRequested;
    blocked.author = "bob".to_string();
    let prs = vec![
        blocked,
        draft,
        pr(3, Group::Mine),
        pr(11, Group::Other),
        building,
        pr(4, Group::RevReq),
    ];
    state(vec![
        repo("acme/widgets", Rollup::Success, prs),
        repo("acme/gadgets", Rollup::Failure, vec![pr(2, Group::Mine)]),
    ])
}

pub fn model() -> Model {
    let mut model = Model::default();
    model.set_state(Some(two_repos()));
    model.set_context(Some("acme/widgets".to_string()));
    model
}

pub fn select(model: &mut Model, item: &Item) {
    let index = model.items().iter().position(|each| each == item).unwrap();
    model.step(isize::MIN);
    model.step(isize::try_from(index).unwrap());
    assert_eq!(model.selected_item(), Some(item));
}
