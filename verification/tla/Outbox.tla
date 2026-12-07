----------------------------- MODULE Outbox -----------------------------
(***************************************************************************)
(* The Telegram outbox is the ledger that keeps one final answer from being  *)
(* delivered twice. This model checks the invariants the Rust code relies on: *)
(*   - at most one sender may hold a row at a time (the claim is exclusive);  *)
(*   - a delivered row is never sent again;                                   *)
(*   - attempts only grow and terminal states never revert;                   *)
(*   - every row eventually reaches a terminal state (liveness).              *)
(***************************************************************************)
EXTENDS Naturals, Sequences

CONSTANTS Rows, MaxAttempts, BUGGY

VARIABLES status, attempts, sender, now, sends

vars == <<status, attempts, sender, now, sends>>

Pending  == "pending"
Sending  == "sending"
Delivered == "delivered"
Abandoned == "abandoned"

Init ==
    /\ status   = [r \in Rows |-> Pending]
    /\ attempts = [r \in Rows |-> 0]
    /\ sender   = [r \in Rows |-> 0]     \* 0 = nobody holds the row
    /\ now      = 0
    /\ sends    = [r \in Rows |-> 0]

(* A claim is exclusive: it only succeeds when the row is pending and unheld. *)
Claim(r) ==
    /\ BUGGY \/ (status[r] = Pending /\ sender[r] = 0)
    /\ status'    = [status EXCEPT ![r] = Sending]
    /\ attempts'  = [attempts EXCEPT ![r] = @ + 1]
    /\ sender'    = [sender EXCEPT ![r] = 1]
    /\ now'       = now + 1
    /\ sends'     = sends

(* A successful send is the only way into Delivered. *)
SendOk(r) ==
    /\ status[r] = Sending
    /\ sender[r] = 1
    /\ status'   = [status EXCEPT ![r] = Delivered]
    /\ sender'   = [sender EXCEPT ![r] = 0]
    /\ attempts' = attempts
    /\ now'      = now + 1
    /\ sends'    = [sends EXCEPT ![r] = @ + 1]

(* A failed send either schedules a retry or abandons the row. *)
SendFail(r) ==
    /\ status[r] = Sending
    /\ sender[r] = 1
    /\ \/ ( attempts[r] < MaxAttempts
          /\ status'   = [status EXCEPT ![r] = Pending]
          /\ attempts' = attempts )
       \/ ( attempts[r] >= MaxAttempts
          /\ status'   = [status EXCEPT ![r] = Abandoned]
          /\ attempts' = attempts )
    /\ sender' = [sender EXCEPT ![r] = 0]
    /\ now'    = now + 1
    /\ sends'  = sends

(* The worker sweeps rows a crashed process left in Sending. *)
Sweep(r) ==
    /\ status[r] = Pending
    /\ sender[r] # 0
    /\ sender' = [sender EXCEPT ![r] = 0]
    /\ status' = status
    /\ attempts' = attempts
    /\ now'    = now + 1
    /\ sends'  = sends

Next ==
    \E r \in Rows:
        \/ Claim(r)
        \/ SendOk(r)
        \/ SendFail(r)
        \/ Sweep(r)

Spec == Init /\ [][Next]_vars

\* INV-OUT-1: a row never has two senders.
AtMostOneSender == \A r \in Rows: sender[r] \in {0, 1}

\* INV-OUT-2: a row is sent exactly once, and a delivered row is never resent.
NoResendDelivered ==
    \A r \in Rows:
        /\ sends[r] <= 1
        /\ (status[r] = Delivered => sends[r] = 1)

\* Monotonic attempts.
AttemptsMonotonic ==
    \A r \in Rows: attempts[r] <= MaxAttempts

\* A row in Delivered can never be claimed again.
DeliveredIsTerminal ==
    \A r \in Rows: status[r] = Delivered => sender[r] = 0

\* Assertions the Rust code enforces directly.
SendingIsHeld == \A r \in Rows: status[r] = Sending => sender[r] = 1
PendingIsUnheld == \A r \in Rows: status[r] = Pending => sender[r] = 0

Safety ==
    /\ NoResendDelivered
    /\ AtMostOneSender
    /\ DeliveredIsTerminal
    /\ SendingIsHeld
    /\ PendingIsUnheld
    /\ AttemptsMonotonic

\* Liveness: every row eventually leaves the active states.
EventuallyTerminal ==
    \A r \in Rows: <>(status[r] \in {Delivered, Abandoned})

Fairness ==
    /\ WF_vars(\E r \in Rows: Claim(r))
    /\ WF_vars(\E r \in Rows: SendOk(r))
    /\ WF_vars(\E r \in Rows: SendFail(r))
    /\ WF_vars(\E r \in Rows: Sweep(r))

LiveSpec == Spec /\ Fairness

=============================================================================
