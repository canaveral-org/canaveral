//! Operator invitations and removal, and the password change.

use super::*;

fn invite(operator: Uuid, setup: &SetupGrant) -> Mutation {
    Mutation::InviteOperator {
        operator_id: operator,
        setup: setup.clone(),
        note: None,
    }
}

fn remove(operator_id: Uuid) -> Mutation {
    Mutation::RemoveOperator { operator_id }
}

fn redeem(setup: &SetupGrant) -> Mutation {
    Mutation::RedeemSetup {
        account_id: setup.verifier.setup_account_id(),
        display_name: "Second operator".into(),
        password: password(),
    }
}

impl World {
    fn attempt(
        &mut self,
        actor: Actor,
        version: Option<Version>,
        mutation: Mutation,
    ) -> Result<(), ErrorCode> {
        let seq = self.next();
        outcome(&run(&mut self.tx, command(actor, seq, version, mutation)))
    }

    fn operators(&self, actor: Actor) -> Result<Vec<Operator>, ErrorCode> {
        let kind = QueryKind::List {
            collection: Collection::Operators,
            after: None,
            limit: 50,
        };
        let View::Page(page) = read_as(&self.tx, actor, kind)? else {
            panic!("operators are not a page");
        };
        Ok(page
            .items
            .into_iter()
            .map(|item| match item {
                Resource::Operator(operator) => operator,
                other => panic!("not an operator: {other:?}"),
            })
            .collect())
    }

    fn operator(&self, id: Uuid) -> Operator {
        match object_resource(&self.tx, operator::operator_object(id)).unwrap() {
            Some(Resource::Operator(operator)) => operator,
            other => panic!("no operator row: {other:?}"),
        }
    }

    fn account(&self, id: Uuid) -> Account {
        match resource(&self.tx, Subject::Account(id)).unwrap() {
            Some(Resource::Account(account)) => account,
            other => panic!("no account: {other:?}"),
        }
    }

    fn me(&self, actor: Actor) -> Result<(), ErrorCode> {
        read_as(&self.tx, actor, QueryKind::Me).map(drop)
    }

    fn signs_in(
        &mut self,
        account_id: Uuid,
        session: u8,
        checked: Version,
    ) -> Result<Actor, ErrorCode> {
        self.attempt(
            Actor::Internal,
            None,
            Mutation::SignIn {
                account_id,
                checked_version: checked,
                session_id: id(2_000 + u128::from(session)),
                verifier: verifier(session),
                expires_at: AT + 10_000,
            },
        )
        .map(|()| Actor::Session(verifier(session)))
    }
}

#[test]
fn only_operators_invite_see_and_remove_operators() {
    let mut world = world();
    let first = world.accounts[&Who::Operator];
    let setup = grant(100);
    for who in Who::ALL {
        if who == Who::Operator {
            continue;
        }
        let actor = world.actor(who);
        for (version, mutation) in [(None, invite(id(700), &setup)), (Some(1), remove(first))] {
            let refused = world.attempt(actor, version, mutation).unwrap_err();
            assert!(
                matches!(refused, ErrorCode::NotFound | ErrorCode::Unauthenticated),
                "{} got {refused:?}",
                who.label()
            );
        }
        assert!(world.operators(actor).is_err(), "{}", who.label());
    }
    assert!(!records::contains(&world.tx, SetupKey::new(setup.verifier)).unwrap());
    let listed = world.operators(world.actor(Who::Operator)).unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        (listed[0].id, listed[0].state),
        (first, OperatorState::Active)
    );
    assert_eq!(listed[0].display_name.as_deref(), Some("Account 1"));
}

#[test]
fn an_operator_invitation_works_once() {
    let mut world = world();
    let operator = world.actor(Who::Operator);
    let first = world.accounts[&Who::Operator];
    let setup = grant(100);
    world.send(operator, None, invite(id(700), &setup));
    let pending = world.operator(id(700));
    assert_eq!(pending.state, OperatorState::Invited);
    assert_eq!(
        (pending.created_by, pending.expires_at),
        (first, Some(setup.expires_at))
    );
    // The same ID or credential cannot be handed out again.
    assert_eq!(
        world.attempt(operator, None, invite(id(700), &grant(101))),
        Err(ErrorCode::AlreadyExists)
    );
    assert_eq!(
        world.attempt(operator, None, invite(id(701), &setup)),
        Err(ErrorCode::AlreadyExists)
    );

    let (second, second_id) = world.redeem(&setup, 101);
    assert!(world.account(second_id).operator);
    let joined = world.operator(id(700));
    assert_eq!(
        (joined.state, joined.account_id),
        (OperatorState::Active, Some(second_id))
    );
    assert_eq!(world.operators(second).unwrap().len(), 2);
    assert_eq!(
        world.attempt(Actor::Setup(setup.verifier), None, redeem(&setup)),
        Err(ErrorCode::InvalidCredentials)
    );
    let member = world.actor(Who::Member);
    let accept = Mutation::AcceptSetup {
        verifier: setup.verifier,
    };
    assert_eq!(
        world.attempt(member, None, accept),
        Err(ErrorCode::InvalidCredentials)
    );
    assert!(!world.account(world.accounts[&Who::Member]).operator);
}

#[test]
fn a_signed_in_person_accepts_an_operator_invitation() {
    let mut world = world();
    let operator = world.actor(Who::Operator);
    let setup = grant(100);
    world.send(operator, None, invite(id(700), &setup));
    let accept = Mutation::AcceptSetup {
        verifier: setup.verifier,
    };
    // An operator cannot use up the invitation meant for someone else.
    assert_eq!(
        world.attempt(operator, None, accept.clone()),
        Err(ErrorCode::AlreadyExists)
    );
    let member = world.actor(Who::Member);
    let Applied::Resource(Resource::Account(account)) = world.send(member, None, accept) else {
        panic!("no account");
    };
    assert!(account.operator && account.version == 2);
    assert_eq!(world.operators(member).unwrap().len(), 2);
    // Their membership of the organisation stays as it was.
    let View::Me(me) = read_as(&world.tx, member, QueryKind::Me).unwrap() else {
        panic!("no account");
    };
    assert_eq!(me.memberships.len(), 1);
}

#[test]
fn an_expired_or_cancelled_operator_invitation_is_refused() {
    let mut world = world();
    let operator = world.actor(Who::Operator);
    let too_long = SetupGrant {
        expires_at: AT + MAX_SETUP_LIFETIME + 1_000,
        ..grant(99)
    };
    for setup in [
        too_long,
        SetupGrant {
            expires_at: AT,
            ..grant(98)
        },
    ] {
        assert_eq!(
            world.attempt(operator, None, invite(id(699), &setup)),
            Err(ErrorCode::InvalidRequest)
        );
    }
    let (cancelled, expired) = (grant(100), grant(101));
    world.send(operator, None, invite(id(700), &cancelled));
    world.send(operator, None, invite(id(701), &expired));
    world.send(operator, Some(1), remove(id(700)));
    assert_eq!(world.operator(id(700)).state, OperatorState::Removed);
    assert_eq!(
        world.attempt(Actor::Setup(cancelled.verifier), None, redeem(&cancelled)),
        Err(ErrorCode::InvalidCredentials)
    );
    advance_fixture_clock(&mut world.tx, expired.expires_at).unwrap();
    assert_eq!(
        world.attempt(Actor::Setup(expired.verifier), None, redeem(&expired)),
        Err(ErrorCode::InvalidCredentials)
    );
    assert_eq!(world.operators(operator).unwrap().len(), 3);
}

#[test]
fn the_last_operator_stays() {
    let mut world = world();
    let operator = world.actor(Who::Operator);
    let first = world.accounts[&Who::Operator];
    assert_eq!(
        world.attempt(operator, Some(1), remove(first)),
        Err(ErrorCode::LastOperator)
    );
    // An invitation nobody used is not a second operator.
    let (setup, open) = (grant(100), grant(102));
    world.send(operator, None, invite(id(700), &setup));
    assert_eq!(
        world.attempt(operator, Some(1), remove(first)),
        Err(ErrorCode::LastOperator)
    );

    let (second, second_id) = world.redeem(&setup, 101);
    world.send(operator, None, invite(id(701), &open));
    assert_eq!(
        world.attempt(second, None, remove(first)),
        Err(ErrorCode::PreconditionRequired)
    );
    assert_eq!(
        world.attempt(second, Some(7), remove(first)),
        Err(ErrorCode::VersionConflict)
    );
    world.send(second, Some(1), remove(first));
    let removed = world.operator(first);
    assert_eq!(
        (removed.state, removed.removed_by, removed.removed_at),
        (OperatorState::Removed, Some(second_id), Some(AT))
    );
    // The session goes on, without the role.
    assert_eq!(world.me(operator), Ok(()));
    assert_eq!(world.operators(operator), Err(ErrorCode::NotFound));
    assert_eq!(
        world.attempt(operator, None, invite(id(702), &grant(103))),
        Err(ErrorCode::NotFound)
    );
    // Nor does a credential they still know bring it back.
    assert_eq!(world.operator(id(701)).state, OperatorState::Removed);
    let accept = Mutation::AcceptSetup {
        verifier: open.verifier,
    };
    assert_eq!(
        world.attempt(operator, None, accept),
        Err(ErrorCode::InvalidCredentials)
    );
    assert_eq!(
        world.attempt(second, Some(2), remove(first)),
        Err(ErrorCode::NotFound)
    );
    assert_eq!(
        world.attempt(second, Some(2), remove(id(700))),
        Err(ErrorCode::LastOperator)
    );
    assert!(world.account(second_id).operator);
}

#[test]
fn a_password_change_ends_every_other_session() {
    let mut world = world();
    let account = world.accounts[&Who::Member];
    let mine = world.actor(Who::Member);
    let other = world.signs_in(account, 110, 1).unwrap();
    let change = |checked_version| Mutation::ChangePassword {
        checked_version,
        password: serde_json::from_value(serde_json::json!("$argon2id$changed")).unwrap(),
    };
    // The daemon names the version it checked the current password against.
    assert_eq!(
        world.attempt(mine, None, change(2)),
        Err(ErrorCode::InvalidCredentials)
    );
    assert_eq!((world.me(mine), world.me(other)), (Ok(()), Ok(())));

    let events = world.tx.change_bounds().unwrap().1;
    world.send(mine, None, change(1));
    assert!(
        world.tx.change_bounds().unwrap().1 > events,
        "open watches never wake"
    );
    assert_eq!(
        (world.me(mine), world.me(other)),
        (Ok(()), Err(ErrorCode::Unauthenticated))
    );
    let View::Session(session) = read_as(&world.tx, mine, QueryKind::Session).unwrap() else {
        panic!("no session");
    };
    let View::Me(me) = read_as(&world.tx, mine, QueryKind::Me).unwrap() else {
        panic!("no account");
    };
    let recorded = me.password_change.unwrap();
    assert_eq!(recorded.session_id, session.id);
    let login = QueryKind::Login {
        account_id: account,
    };
    let View::Login {
        password, version, ..
    } = read_as(&world.tx, Actor::Internal, login).unwrap()
    else {
        panic!("no login");
    };
    assert_eq!(version, 2);
    assert_ne!(password, super::password());
    // A sign-in that checked the old password is too late.
    assert_eq!(
        world.signs_in(account, 111, 1),
        Err(ErrorCode::InvalidCredentials)
    );
    // A new sign-in counts at once, in the same second.
    let fresh = world.signs_in(account, 112, 2).unwrap();
    assert_eq!(world.me(fresh), Ok(()));
    world.send(fresh, None, change(2));
    assert_eq!(
        (world.me(mine), world.me(fresh)),
        (Err(ErrorCode::Unauthenticated), Ok(()))
    );
    // Nobody else's sessions are touched.
    assert_eq!(world.me(world.actor(Who::Owner)), Ok(()));
}

/// The domain cannot check the current password, so a node that is no control
/// voter may not pass a password change on, whatever session it holds.
#[test]
fn a_password_change_is_relayed_by_a_control_voter_only() {
    let world = world();
    let change = command(
        world.actor(Who::Member),
        1,
        None,
        Mutation::ChangePassword {
            checked_version: 1,
            password: password(),
        },
    );
    assert_eq!(
        crate::relay_authority(&change, HOST, id(90)),
        Some(crate::RelayAuthority::Voter)
    );
}
