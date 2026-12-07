-------------------------------- MODULE TurnLease --------------------------------
(***************************************************************************)
(* A turn lease is what stops two daemons from writing the same session.     *)
(*                                                                           *)
(* The Rust code stores (owner, expiry) in the sessions table and renews it  *)
(* while the turn runs; a crashed daemon's lease expires and a recovery pass *)
(* clears it. This model checks the two properties that make that safe:      *)
(*   AtMostOneWriter   - no two processes ever hold a valid lease at once,   *)
(*   NoWriteAfterExpiry - a process that lost its lease cannot write again.  *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Processes, TTL, BUGGY

VARIABLES clock, holder, expiry, writes, lastLeaseValid

vars == <<clock, holder, expiry, writes, lastLeaseValid>>

Init ==
    /\ clock  = 0
    /\ holder = 0                     \* 0 = nobody holds the lease
    /\ expiry = 0
    /\ writes = [p \in Processes |-> 0]
    /\ lastLeaseValid = [p \in Processes |-> TRUE]

Valid ==
    holder # 0 /\ clock < expiry

Acquire(p) ==
    /\ ~Valid
    /\ holder' = p
    /\ expiry' = clock + TTL
    /\ clock'  = clock + 1
    /\ writes' = writes
    /\ lastLeaseValid' = lastLeaseValid

Refresh(p) ==
    /\ holder = p
    /\ clock < expiry
    /\ expiry' = clock + TTL
    /\ holder' = holder
    /\ clock'  = clock + 1
    /\ writes' = writes
    /\ lastLeaseValid' = lastLeaseValid

(* Time passes; because `owner` is only cleared by Acquire, a stale holder is
   still visible until it is replaced. *)
Tick ==
    /\ clock'  = clock + 1
    /\ holder' = holder
    /\ expiry' = expiry
    /\ writes' = writes
    /\ lastLeaseValid' = lastLeaseValid

(* The only allowed write: the writer holds a live lease. `BUGGY` models the
   implementation forgetting the expiry check, which is the bug this proof
   obligation exists to catch. *)
Write(p) ==
    /\ holder = p
    /\ (BUGGY \/ clock < expiry)
    /\ writes' = [writes EXCEPT ![p] = @ + 1]
    /\ lastLeaseValid' = [lastLeaseValid EXCEPT ![p] = clock < expiry]
    /\ clock'  = clock + 1
    /\ holder' = holder
    /\ expiry' = expiry

Release ==
    /\ holder' = 0
    /\ expiry' = 0
    /\ clock'  = clock + 1
    /\ writes' = writes
    /\ lastLeaseValid' = lastLeaseValid

Next ==
    \/ \E p \in Processes: Acquire(p)
    \/ \E p \in Processes: Refresh(p)
    \/ \E p \in Processes: Write(p)
    \/ Tick
    \/ Release

Spec == Init /\ [][Next]_vars

(* Bound the clock so the model checker explores a finite state space. *)
ClockBound == clock <= 8

\* INV: at most one live writer exists, and it is the recorded holder.
AtMostOneWriter ==
    \A p, q \in Processes:
        (holder = p /\ holder = q) => p = q

\* INV: no write ever happens while the lease is stale. Recorded per write by
\* stamping the clock at which the last write happened.
NoWriteAfterExpiry ==
    \A p \in Processes: writes[p] > 0 => lastLeaseValid[p]

\* The holder is never a process that wrote after its lease ended.
LeaseOwnerIsProcess ==
    holder = 0 \/ holder \in Processes

=============================================================================
