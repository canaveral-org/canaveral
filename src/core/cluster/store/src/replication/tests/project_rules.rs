//! Voters agree on entries from before only project owners could build,
//! whatever each of them had applied when it was upgraded.

use super::*;
use crate::format::before_gate;
use crate::tests::project_roles::{
    copy_closed, create_service, earlier_entry, keep_only_the_log, logged, seed_member,
    seed_project, set_schema,
};
use crate::tests::{command, committed_rows};
use canaveral_domain::{Applied, ErrorCode, ProjectRole};

#[tokio::test(start_paused = true)]
async fn upgraded_voters_agree_on_earlier_entries_and_never_adopt_an_uncommitted_one() {
    let seed = 308;
    let mut group = Group::start(seed, 3).await;
    let project = seed_project(group.node(0)).await;
    let member = seed_member(group.node(0), project, ProjectRole::Member).await;
    let settled = group.node(0).database.run(|handle| {
        Ok(crate::raft::last_applied(&handle.connection)?
            .unwrap()
            .index)
    });
    let settled = settled.await.unwrap();
    group.applied(2, settled).await;

    // Voter 2's rows as they were before the build.
    group.stop(2).await;
    let before = group.directory.path().join("before.db");
    copy_closed(&group.path(2), &before);
    group.restart(2).await;

    let leader = group.leader(usize::MAX).await;
    let built = command(member, 8100, None, create_service(project, 820));
    let acknowledged = group
        .node(leader)
        .raft
        .client_write(earlier_entry(built))
        .await
        .unwrap();
    assert!(
        matches!(acknowledged.data, Some(Outcome::V1(Applied::Resource(_)))),
        "seed {seed}: {:?}",
        acknowledged.data
    );
    for index in 0..3 {
        group.applied(index, acknowledged.log_id.index).await;
    }
    let expected = committed_rows(group.node(leader)).await;

    // The leader logs one more, which no other voter receives.
    let others: Vec<usize> = (0..3).filter(|index| *index != leader).collect();
    for other in &others {
        group.network.cut(group.id(leader), group.id(*other), true);
        group.network.cut(group.id(*other), group.id(leader), true);
    }
    let unsent = command(member, 8101, None, create_service(project, 821));
    let unanswered = tokio::time::timeout(
        Duration::from_millis(500),
        group.node(leader).raft.client_write(earlier_entry(unsent)),
    )
    .await;
    assert!(!matches!(unanswered, Ok(Ok(_))), "seed {seed}");
    for index in 0..3 {
        group.stop(index).await;
    }
    assert!(logged(&group.path(leader), 821).is_some(), "seed {seed}");
    for other in &others {
        assert!(logged(&group.path(*other), 821).is_none(), "seed {seed}");
    }

    // Voter 2 keeps the build's entry and loses its rows. All three upgrade.
    assert_ne!(leader, 2, "seed {seed}");
    keep_only_the_log(&before, &group.path(2));
    copy_closed(&before, &group.path(2));
    for index in 0..3 {
        set_schema(&group.path(index), before_gate::SCHEMA_VERSION);
    }
    for other in &others {
        group.network.cut(group.id(leader), group.id(*other), false);
        group.network.cut(group.id(*other), group.id(leader), false);
    }
    for other in &others {
        group.restart(*other).await;
    }
    let elected = group.leader(leader).await;
    let refused = group
        .node(elected)
        .propose(command(member, 8102, None, create_service(project, 822)))
        .await
        .unwrap();
    assert_eq!(refused, Applied::Rejected(ErrorCode::Forbidden).into());
    group.restart(leader).await;
    let last = group.node(elected).database.run(|handle| {
        Ok(crate::raft::last_applied(&handle.connection)?
            .unwrap()
            .index)
    });
    let last = last.await.unwrap();
    for index in 0..3 {
        group.applied(index, last).await;
        assert_eq!(
            committed_rows(group.node(index)).await,
            expected,
            "seed {seed}: voter {index}"
        );
    }
    for index in 0..3 {
        group.stop(index).await;
        let path = group.path(index);
        assert!(!logged(&path, 820).unwrap().contains("owners_build"));
        assert!(logged(&path, 821).is_none(), "seed {seed}: voter {index}");
        assert!(logged(&path, 822)
            .unwrap()
            .contains("fence_removed_ephemerals"));
    }
}

#[tokio::test(start_paused = true)]
async fn schema_59_voters_agree_after_replaying_lost_role_rows() {
    use crate::format::before_admins_build;
    use crate::tests::project_roles::{role_history, schema_59_entry, MEMBER};
    use canaveral_domain::{Actor, Command, Mutation, Query, QueryKind, Resource, View};

    let mut group = Group::start(309, 3).await;
    let project = seed_project(group.node(0)).await;
    let person = seed_member(group.node(0), project, ProjectRole::Viewer).await;
    let settled = group.node(0).health().await.unwrap().last_applied.unwrap();
    group.applied(2, settled).await;

    group.stop(2).await;
    let before = group.directory.path().join("before-roles.db");
    copy_closed(&group.path(2), &before);
    group.restart(2).await;

    let leader = group.leader(usize::MAX).await;
    let history = role_history(group.node(leader), project).await;
    let mutation = |role| Mutation::EditProjectMember {
        project,
        member_id: MEMBER,
        role,
    };
    let mut last = settled;
    for (offset, role, expected) in [
        (0, ProjectRole::Member, false),
        (1, ProjectRole::Admin, true),
    ] {
        let changed = group
            .node(leader)
            .raft
            .client_write(schema_59_entry(command(
                crate::tests::operator(),
                8200 + offset * 2,
                Some(1 + offset),
                mutation(role),
            )))
            .await
            .unwrap();
        assert!(matches!(
            changed.data,
            Some(Outcome::V1(Applied::Resource(_)))
        ));
        let build = group
            .node(leader)
            .raft
            .client_write(schema_59_entry(command(
                person,
                8201 + offset * 2,
                None,
                create_service(project, 840 + u128::from(offset)),
            )))
            .await
            .unwrap();
        if expected {
            assert!(matches!(
                build.data,
                Some(Outcome::V1(Applied::Resource(_)))
            ));
        } else {
            assert_eq!(
                build.data,
                Some(Applied::Rejected(ErrorCode::Forbidden).into())
            );
        }
        last = build.log_id.index;
    }
    for index in 0..3 {
        group.applied(index, last).await;
    }
    let expected = committed_rows(group.node(leader)).await;
    for index in 0..3 {
        group.stop(index).await;
    }
    keep_only_the_log(&before, &group.path(2));
    copy_closed(&before, &group.path(2));
    for index in 0..3 {
        set_schema(&group.path(index), before_admins_build::SCHEMA_VERSION);
        group.restart(index).await;
    }
    let leader = group.leader(usize::MAX).await;
    for index in 0..3 {
        group.applied(index, last).await;
        assert_eq!(
            committed_rows(group.node(index)).await,
            expected,
            "voter {index}"
        );
        assert_eq!(role_history(group.node(index), project).await, history);
    }
    async fn committed_time(store: &SqliteStore) -> u64 {
        let View::Clock(at) = store
            .read(Query {
                actor: Actor::Internal,
                at: 0,
                kind: QueryKind::Clock,
            })
            .await
            .unwrap()
            .unwrap()
            .value
        else {
            panic!("missing committed clock");
        };
        at
    }
    let clock = committed_time(group.node(leader)).await;
    let proposed_at = clock + 23 * 60;
    let Command::V2(mut change) = command(
        crate::tests::operator(),
        8204,
        Some(3),
        mutation(ProjectRole::Member),
    );
    change.at = proposed_at;
    let applied = group
        .node(leader)
        .raft
        .client_write(Prepared::local(Command::V2(change)))
        .await
        .unwrap();
    assert!(matches!(
        applied.data,
        Some(Outcome::V1(Applied::Resource(Resource::ProjectMember(_))))
    ));
    for index in 0..3 {
        group.applied(index, applied.log_id.index).await;
        let current = role_history(group.node(index), project).await;
        let Resource::ProjectRoleChange(change) = &current[0] else {
            panic!("missing role change");
        };
        assert_eq!(change.changed_at, proposed_at);
        assert_eq!(&current[1..], history);
        assert_eq!(committed_time(group.node(index)).await, clock);
    }
    group.close().await;
}

/// A setting that was logged under the rule from before settings changes
/// nothing on any voter. One logged under its own rule gives every voter the
/// same rows, also the voter that has to replay it after an upgrade.
#[tokio::test(start_paused = true)]
async fn voters_agree_on_settings_and_refuse_one_under_an_earlier_rule() {
    use crate::format::before_settings;
    use canaveral_domain::{
        settings::{edit, SettingsPlace},
        CommandRules, Mutation,
    };

    let mut group = Group::start(311, 3).await;
    seed_project(group.node(0)).await;
    let settled = group.node(0).health().await.unwrap().last_applied.unwrap();
    for index in 0..3 {
        group.applied(index, settled).await;
    }
    group.stop(2).await;
    let before = group.directory.path().join("before-settings.db");
    copy_closed(&group.path(2), &before);
    group.restart(2).await;

    let change = |sequence, version, days: Option<u64>| {
        let (place, key) = (SettingsPlace::Cluster, "paused_microvm.retention");
        let edit = edit(place, key, days.is_none(), days.map(Into::into), None).unwrap();
        let key = key.to_owned();
        command(
            crate::tests::operator(),
            sequence,
            Some(version),
            Mutation::ChangeSetting { place, key, edit },
        )
    };
    let leader = group.leader(usize::MAX).await;
    let untouched = committed_rows(group.node(leader)).await;
    let earlier = Prepared::Command {
        command: Box::new(change(8300, 1, Some(30))),
        forwarded_by: None,
        rules: CommandRules::LevelOrder,
    };
    let refused = group.node(leader).raft.client_write(earlier).await.unwrap();
    assert_eq!(
        refused.data,
        Some(Applied::Rejected(ErrorCode::InvalidRequest).into())
    );
    for index in 0..3 {
        group.applied(index, refused.log_id.index).await;
        assert_eq!(committed_rows(group.node(index)).await, untouched);
    }

    // The versions before settings do not know this envelope.
    let entry = serde_json::to_value(Prepared::local(change(8301, 1, Some(30)))).unwrap();
    assert_eq!(
        entry.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["fence_removed_ephemerals"]
    );
    let mut last = 0;
    for (sequence, version, days) in [(8301, 1, Some(30)), (8302, 2, Some(7)), (8303, 3, None)] {
        let applied = group
            .node(leader)
            .raft
            .client_write(Prepared::local(change(sequence, version, days)))
            .await
            .unwrap();
        assert_eq!(applied.data, Some(Applied::Empty.into()));
        last = applied.log_id.index;
    }
    for index in 0..3 {
        group.applied(index, last).await;
    }
    let expected = committed_rows(group.node(leader)).await;
    assert_ne!(expected, untouched);

    for index in 0..3 {
        group.stop(index).await;
    }
    keep_only_the_log(&before, &group.path(2));
    copy_closed(&before, &group.path(2));
    for index in 0..3 {
        set_schema(&group.path(index), before_settings::SCHEMA_VERSION);
        group.restart(index).await;
    }
    group.leader(usize::MAX).await;
    for index in 0..3 {
        group.applied(index, last).await;
        assert_eq!(
            committed_rows(group.node(index)).await,
            expected,
            "voter {index}"
        );
    }
    group.close().await;
}
