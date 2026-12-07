------------ MODULE CronDispatch ------------
(***************************************************************************)
(* Cron dispatch: a due slot must run at most once, the schedule must be     *)
(* advanced before the run is dispatched, and `jobs.json` is only rewritten  *)
(* when something actually changed.                                          *)
(***************************************************************************)
EXTENDS Naturals, FiniteSets

CONSTANTS Slots, BUGGY

VARIABLES next_run, dispatched, dirty, writes

vars == <<next_run, dispatched, dirty, writes>>

Init ==
    /\ next_run   = 0
    /\ dispatched = [s \in Slots |-> 0]
    /\ dirty      = FALSE
    /\ writes     = 0

Due(s) == s >= next_run

(* Advance the schedule and mark the file dirty. *)
Advance(s) ==
    /\ Due(s)
    /\ next_run' = s + 1
    /\ dirty'    = TRUE
    /\ dispatched' = dispatched
    /\ writes'   = writes

(* Dispatch requires the slot to have been advanced past already. *)
Dispatch(s) ==
    /\ s < next_run
    /\ (BUGGY \/ dispatched[s] = 0)
    /\ dispatched' = [dispatched EXCEPT ![s] = @ + 1]
    /\ dirty' = dirty
    /\ next_run' = next_run
    /\ writes' = writes

(* Persist only when dirty; this is the only writer. *)
Flush ==
    /\ dirty
    /\ writes' = writes + 1
    /\ dirty'  = FALSE
    /\ next_run' = next_run
    /\ dispatched' = dispatched

(* An empty tick observes nothing due and must not write. *)
EmptyTick ==
    /\ \A s \in Slots: ~Due(s)
    /\ writes' = writes
    /\ UNCHANGED <<next_run, dispatched, dirty>>

Next ==
    \/ \E s \in Slots: Advance(s)
    \/ \E s \in Slots: Dispatch(s)
    \/ Flush
    \/ EmptyTick

Spec == Init /\ [][Next]_vars

\* INV-CRON-2: one due slot dispatches at most once.
AtMostOncePerSlot == \A s \in Slots: dispatched[s] <= 1

\* A dispatch only ever happens for a slot the schedule has moved past.
AdvanceBeforeDispatch == \A s \in Slots: dispatched[s] > 0 => s < next_run

\* INV-CRON-1: writes only follow an actual advance.
DirtyOnlyWrite == writes > 0 => next_run > 0

============================================
