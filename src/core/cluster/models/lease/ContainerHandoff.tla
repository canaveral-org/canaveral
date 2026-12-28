-------------------------- MODULE ContainerHandoff --------------------------
EXTENDS Naturals

CONSTANT Mutation, Mode
VARIABLE s

(* One running container while one voter becomes three and then a single
   other one. Consensus is an input: Commit stands for an entry of the
   current leader that a quorum of the exact current lists holds. The joint
   and seal evidence behind Change is checked in JointLease and
   MembershipTurnover. A container gets grants only, never promises.
   In the prompt search a tick is the 15 seconds between two host reports,
   so the lease takes six. The safety search needs no such scale. *)
Lists == << <<{1}>>, <<{1},{1,2,3}>>, <<{1,2,3}>>, <<{1,2,3},{2}>>, <<{2}>> >>
Final == 5
Voters == 1..3
Signers(c) == UNION {Lists[c][i]: i \in DOMAIN Lists[c]}
Prompt == Mode = "prompt"
D == IF Prompt THEN 6 ELSE 3
StopTail == 1
Horizon == IF Prompt THEN 14 ELSE 9
NoRequest == [at |-> 0, list |-> 0]
NoGrant == [at |-> 0, list |-> 0, by |-> 0, committed |-> FALSE]

(* "since" is the later of the leader's election and its last applied grant,
   the two samples that a committed loss waits for. *)
Init ==
    s = [t |-> 0, list |-> 1, leader |-> 1, former |-> 0, elections |-> 0,
         since |-> 0, entry |-> NoGrant, mail |-> NoGrant,
         known |-> 1, before |-> 1, pin |-> 1, request |-> NoRequest,
         due |-> D, last |-> 0, forged |-> FALSE, late |-> FALSE,
         halted |-> FALSE, lost |-> FALSE]

Later(x, y) == IF x >= y THEN x ELSE y
Running == s.t < s.due /\ ~s.halted
Live == s.t < s.due + StopTail /\ ~s.halted

(* A host that reports in time knows, one report later, the lists that were
   committed at the previous one, and renews whenever its pin is current. *)
OnTime ==
    /\ s.leader # 0 /\ s.known >= s.before
    /\ Mutation = "never-follow" \/ s.pin = s.known
    /\ s.pin = s.list => s.due = s.t + D
(* An expired request, entry or grant has no effect any more. *)
Fresh(x, none) == IF x.at + D > s.t + 1 THEN x ELSE none
Tick ==
    /\ s.t < Horizon /\ (Prompt => OnTime)
    /\ s' = [s EXCEPT !.t = @ + 1, !.before = IF Prompt THEN s.list ELSE 1,
                      !.request = Fresh(@, NoRequest),
                      !.entry = Fresh(@, NoGrant), !.mail = Fresh(@, NoGrant)]

(* A leader signs only in its own term and under the lists it committed for,
   so an unsigned entry ends with either. A leader outside the new lists
   steps down once they are committed. *)
Change ==
    /\ s.list < Final /\ s.leader # 0
    /\ LET stays == s.leader \in Signers(s.list + 1)
       IN s' = [s EXCEPT !.list = @ + 1, !.entry = NoGrant,
                         !.leader = IF stays THEN @ ELSE 0,
                         !.former = IF stays THEN @ ELSE s.leader,
                         !.since = IF Mutation = "forget-cutoff" THEN 0 ELSE @]
Elect(v) ==
    /\ s.elections < 2 /\ v \in Signers(s.list) /\ v # s.leader
    /\ s' = [s EXCEPT !.elections = @ + 1, !.leader = v, !.since = s.t,
                      !.entry = NoGrant,
                      !.former = IF s.leader = 0 THEN @ ELSE s.leader]

(* The store refuses a request that names other lists than its current ones,
   and one for a host it declared lost. *)
Commit ==
    /\ s.leader # 0 /\ ~s.lost /\ s.request # NoRequest /\ s.request.list = s.list
    /\ s' = [s EXCEPT !.since = s.t,
                      !.entry = [at |-> s.request.at, list |-> s.request.list,
                                 by |-> s.leader, committed |-> TRUE]]
Sign ==
    /\ s.entry # NoGrant
    /\ s' = [s EXCEPT !.entry = NoGrant, !.mail = s.entry]

(* The host matches a grant to its one open request, so one grant in flight
   is enough. A deposed leader still has a key that the host trusts, but
   nothing it appends commits. A removed voter's key may sign anything. *)
Forge(v) ==
    s' = [s EXCEPT !.mail = [at |-> s.request.at, list |-> s.request.list,
                             by |-> v, committed |-> FALSE]]
FormerSigns ==
    /\ Mutation = "former-signs" /\ s.request # NoRequest
    /\ s.former \in Signers(s.request.list)
    /\ Forge(s.former)
RemovedSigns(v) ==
    /\ s.request.list > 1
    /\ v \in Signers(s.request.list - 1) \ Signers(s.request.list)
    /\ Forge(v)

Learn ==
    /\ s.known < s.list
    /\ s' = [s EXCEPT !.known = s.list]
(* One signed step at a time. The deadline stays; the open request goes. *)
Follow ==
    /\ Running /\ s.pin < s.known /\ Mutation # "never-follow"
    /\ s' = [s EXCEPT !.pin = @ + 1, !.request = NoRequest,
                      !.due = IF Mutation = "restart-lease" THEN s.t + D ELSE @]
Record ==
    /\ Running /\ (s.request = NoRequest \/ s.request.at < s.t)
    /\ s' = [s EXCEPT !.request = [at |-> s.t, list |-> s.pin]]
Accepts(g) ==
    /\ Running /\ g.list = s.pin
    /\ s.request = [at |-> g.at, list |-> g.list]
    /\ g.by \in Signers(s.pin) \/ Mutation = "any-signer"
Receive ==
    LET g == s.mail IN
    /\ g # NoGrant
    /\ s' = IF Accepts(g)
            THEN [s EXCEPT !.mail = NoGrant, !.request = NoRequest,
                           !.due = Later(@, g.at + D), !.last = g.list,
                           !.late = @ \/ g.list < s.list,
                           !.forged = @ \/ ~g.committed]
            ELSE [s EXCEPT !.mail = NoGrant]
(* Any voter, also a deposed or removed one, can answer with a refusal. *)
Refused ==
    /\ Mutation = "refusal-stops" /\ Running /\ s.request # NoRequest
    /\ s' = [s EXCEPT !.halted = TRUE]

DeclareLost ==
    /\ s.leader # 0 /\ ~s.lost /\ s.t >= s.since + D + StopTail
    /\ s' = [s EXCEPT !.lost = TRUE]

Next ==
    \/ Tick \/ Change \/ Commit \/ Sign \/ FormerSigns
    \/ Learn \/ Follow \/ Record \/ Receive \/ Refused \/ DeclareLost
    \/ \E v \in Voters: Elect(v) \/ RemovedSigns(v)
Spec == Init /\ [][Next]_s

(* Control replaces the container after a committed loss. *)
Guarantee == s.lost => ~Live
Backed == ~s.forged
OnlyItsLeaseStopsIt == ~s.halted
StaysAlive == Prompt => Running

NoSurvivor == ~(Running /\ s.last = Final /\ s.due > 2 * D)
NoLateGrant == ~s.late
NoLossAfterHandoff == ~(s.lost /\ s.last = Final)
=============================================================================
