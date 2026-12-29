# Assurance

What a certificate from `conform prove` is worth: what is claimed, on what evidence, and what is not claimed. Transitions, rules and the other
words are those of [How to write a model](model.md).

There are three kinds of evidence. **Proved** means that Lean 4 checked a proof, for any number of objects and any firing order. **Seen**
means that a search took the transitions, with a few objects. **Tested** means that our tests try it.

| Claim | Support | Limits |
| --- | --- | --- |
| An object is in at most one place, and the objects of a shared place exist | proved | |
| The rules of the model hold: `buf.validate` rules, `invariant`, and that an object in an exclusive shared place is there with one of each other kind | proved | correlation places (`correlation: true`) are many-to-many and have no 1-to-1 multiplicity proof; the numbers of the proof have no limit in size; [more](#the-lean-proofs) |
| A transition or state that the plain net cannot reach never happens | exact calculation (plain net) | guards, ids and time only remove runs; [more](#the-analysis) |
| From each state that an object got to, some transitions bring an object to an end | seen | it can happen, not that it can for each object; [more](#the-ways-to-an-end) |
| At a deadline with `on_leave_by`, one of its transitions is possible | proved | not that it is taken in time; [more](#deadlines-and-spontaneous-transitions) |
| Spontaneous transitions and deliveries of messages come to an end | proved | not counting the transitions of deadlines; [more](#deadlines-and-spontaneous-transitions) |
| A message that waits can still be received | proved | not that it is received; [more](#parts-and-messages) |
| A change of the model keeps the new rules and leaves no object where nothing takes it | proved | the messages that wait are not in the proof; [more](#migrations) |
| The server allows a transition only if the model does, and records it whole or not at all | tested | [more](#the-engine-and-the-server) |
| The model that runs is the one that the certificate names | tested | the certificate is not signed; [more](#the-certificate) |
| The history is complete, and the stored states follow from it | tested | nobody checks your database for it |
| Something will happen | not covered | only that it can |
| The rules are the right ones, your services do their work, the values in a request are true | not covered | |

`conform prove` writes a certificate only if the net analysis finds no broken rule, the ways to an end and the messages are in order, and Lean proves
everything it is asked. The claims in the table hold for the model as it is written.

## The analysis

Instead of listing every combination of objects across joined parts, `prove` reads the model as a Petri net (states, boolean complement places for
`bool` fields that guards read, shared places, and one place per channel).

- **Cannot happen:** unmarked cotraps (Reisig, *Understanding Petri Nets*, Ch. 10.2, Theorem 7) and the marking equation over natural numbers
  with unmarked-cotrap cuts (Ch. 15.2, Theorems 21–22; Colom & Silva 1991; Esparza & Melzer 2000). Guards, ids, deadlines, turns and
  priority only remove runs, so a transition or state that is unreachable in the plain net is unreachable in the model too.
- **Variable arcs and `select`.** The marking equation samples zero and one object for caller-selected sets and `select` arcs, and one
  for a transfer (`all`). When larger bindings are possible, failure to find a solution is inconclusive. The checker verifies every selected
  id. For `all` it checks equality with the entire input place during firing and replay. For `select` it checks exact equality with every
  token matching the reference filter and/or correlation input places (possibly empty), and the search computes that set deterministically
  from the marking without branching over subsets. The engine takes an exclusive lock on the `object` table for `all` and `select`, which
  can delay unrelated writers. See the [binding and synchronization definitions](model.md#places-and-transitions), the `multi_state` and
  `search` tests, and the engine's `calls` and `receive` tests.
- **Can happen:** a solution of the marking equation gives how many times each transition would occur, not the order. Each candidate is replayed on the
  engine's own checker in deterministic order, up to a fixed replay budget (up to 8 objects of each type and 8 messages in flight per channel as
  needed, though the report names the largest count actually used). Only a replayed run counts as evidence.
- **Deadlines, bursts and turns:** the marking equation is untimed (Ch. 6, p. 57). Deadlines, bursts of close deadlines and the server's turns
  between messages and spontaneous transitions are enforced during replay (Merlin & Farber 1976; Berthomieu & Diaz 1991). Each transition happens later than
  the one before, by less than any duration in the model, and a caller can wait for a while (longer than any number of transitions, shorter than any
  duration). Two deadlines are close if only the time of transitions lies between them, and no such while.
- **Time guards:** when a guard reads `event.time`, replay also waits at the millisecond boundaries where that comparison may change truth value.
  This supports search for a run that needs a caller to wait; it does not claim that a caller will make that call.
- **Numbers in a request:** 0, 1, 2 and the numbers in the guards of the transition. A `bool` has both values, a reference every id, a time one value.
  What no rule and no message depends on has one value.
- **When Lean refuses a rule:** Lean proves every rule for any number of objects. When Lean
  refuses one, `prove` runs a bounded A* search targeting the transition Lean flagged, guided by the marking equation as an admissible lower bound on
  remaining transitions (Ch. 15.2, Theorem 21; Adriansyah, van Dongen & van der Aalst 2011), to print the shortest counterexample run. If no
  counterexample is found within the search budget, `prove` still exits 1 with Lean's message.

## The ways to an end

The claim: from every state that an object got to in the analysis, some run brings one and the same object to a terminal state. The server's
own code took each transition of that run. It was found by projecting the net onto two colors (one tracked object and the rest; Reisig Ch. 13),
solving the marking equation with unmarked-cotrap cuts from the reached marking (or from the empty system if the object must be prepared before
entering the state), and replaying the transitions on the checker. `prove` says how many objects were used.

That run is an firing order that one server can have. It does not count on a caller who is faster than Conform, or on Conform being fast.
From that state on:

- Callers do something only when Conform has nothing to do by itself: no message that somebody takes, no deadline that is over and no
  spontaneous transition. A server fires such a transition at once, so nobody can count on a call that comes before it.
- No transition and no call comes between two [close](#the-analysis) deadlines. The second one may be over before the transition is done.
- Messages and the transitions that Conform takes by itself take turns, as in the server: one message, then one deadline or spontaneous transition. After
  a time with nothing to do it begins with a message. If one kind has nothing to do, the other goes on. A call can be recorded in the middle
  of a round, after Conform looked for a message. Then Conform's own transition comes first. `prove` does not count on that order. If a turn fails,
  for example because the database does not answer, the other kind goes on. The order of turns is then not kept.

A call before a deadline that is a while or a duration away does count. So does a run in which the second of two close deadlines comes before
Conform fires a transition that it could take. The run may need Conform to be slower than the gap between two close deadlines. A server that keeps
up may never have it.

This shows that it can happen, not that it can happen for each object. Two objects in the same state can differ, and one that ends says
nothing about the other. An object can still be stuck through:

- guards and the values of fields;
- counts: how many objects there are, and how many a transition takes;
- which object a message names, or a reference that a guard compares;
- time: the run may need a call before some deadline, or a caller who waits.

Nor does it say that anybody fires the transitions.

If no strict (non-racing, in-turn) replay ends the object, `prove` also tries non-strict replay so that a state reachable only through a race
is still caught and refused with exit 2 rather than certified. States that no run reached are not covered, and the line "Checked" of the report
names them.

What `prove` answers:

- **Exit 1** only if the fault is shown: an object got to the state, and as the model is written no transitions lead from there to an end.
- **Exit 2**, not decided, if it rests on "no run was found": the model has transitions that lead to an end, but no run took an object there (for
  example because a guard or timing rule blocked the candidate from the marking equation). The same goes for a state that no
  run reached and that has no way to an end as written, and for a channel that no run used. The message names the transitions that no run took, the
  most objects that the analysis had, and whether a limit was hit. If an object got to an end only because a caller was faster than Conform,
  the message names the call and the transition of Conform that comes first. If a transition or a call had to be faster than a close deadline, it names
  that transition and the state with the deadline. If a transition was out of turn, it names that transition and the one whose turn it was.

Tests compare this check with the exhaustive graph of all runs (`search_each`), for every small model of certain shapes. A separate test replays runs on the real engine to verify which transitions are taken.

## The Lean proofs

Conform generates theorem statements and proofs for the supplied model. The following references explain the methods.
The precise claims and assumptions come from the generated Lean definitions.

| What Lean checks | Where the statement comes from |
| --- | --- |
| At most one state per object | The generated state maps each id to an optional state. Uniqueness follows from that representation, even without reachability. See [`emit_single_token`](../crates/conform-lean/src/emitter.rs). |
| A model invariant holds in every reachable marking | The model supplies the predicate. Conform checks it initially and proves preservation by each firing, using [inductive invariance](https://lamport.azurewebsites.net/tla/inductive-invariant.pdf). |
| Automatic firings stop | Conform constructs a decreasing nonnegative sum over objects and messages. [Zuleger](https://arxiv.org/abs/1710.10292) describes ranking functions for vector addition systems. Conform's [bound on runs](../crates/conform-lean/src/settle.rs) uses its own definition of automatic firing. |
| A deadline has an enabled response, a message can reach a receiver, or a migration preserves rules | These are Conform-specific obligations. See [the emitter](../crates/conform-lean/src/emitter.rs) and [the receiver proofs](../crates/conform-lean/src/receive.rs). |

The marking equation and cotrap calculations above belong to the Rust analysis. Lean checks the generated proof terms separately. A shared place
is written for Lean as pairs of objects; exclusive shared places get 1-to-1 multiplicity proofs, while correlation places (`correlation: true`)
are many-to-many relations whose endpoint liveness (`thm_rel_endpoints_live`) is still proved. For `select` arcs on channel receivers and
spontaneous transitions, Lean encodes maximality directly on the transition (`h_where`, `h_all`), constructs exact filtered bindings over the
finite set of live objects for `thm_receivable`, and proves non-increasing energy over selected objects for `thm_settles`. Every theorem may
rest only on Lean's three usual axioms (`propext`, `Classical.choice`, `Quot.sound`), and Conform checks which ones Lean reports.

- **The translation is tested, not proved.** Conform writes the model down for Lean. If it wrote it wrongly, Lean would prove something
  else.
- **Numbers** have no limit in Lean. The engine refuses a transition whose result does not fit its field, so a transition that is possible in the proof
  can be refused.
- **Time guards** compare integer milliseconds in Lean. The engine tests the actual firing time. The search samples
  request times and tries boundaries for guards that read `event.time`. It does not exhaust real-time schedules.
- **A rule that is not proved may still be true.** Each rule is proved by itself, without the other rules of the model. `prove` names the rule
  and the transitions at which it failed.

**When Lean fails.** A rule is "not proved" only if its proof ended in a way that a missing rule explains: a message that Conform put there,
a tactic that gave up (`grind`, `omega`, `simp` without progress), or goals that were left. The limits of Lean's time and recursion count
too, and the report says that they tell nothing about the rule. Any other error, at a rule or elsewhere, is reported as a fault in Conform,
with no verdict and exit 2. If Lean itself crashes, nothing is known. A proof that Conform wrote wrongly can still end like a missing rule.
It is then reported as "not proved", never as proved.

## Deadlines and spontaneous transitions

**Deadlines.** For each state with `on_leave_by`, Lean proves: whenever an object is in that state, one of the named transitions can take this
very object.

- Time is not in the proof: the transition is possible at any moment in the state. That the clock takes it is the work of the server, which is
  tested.
- The reason must follow from the rules of the model. A deadline that can always be met for a reason that no rule states is refused.
- Reasons that need counting are not found.
- Transitions that take their objects from more than 256 combinations of states are refused.
- A number that does not fit its field can make the server refuse a transition that the proof allows. The server then reports that the proof and
  the engine disagree, and the object keeps its state.
- Objects that a migration put into the state are not covered: the proof starts from an empty system of this version.
- The report names the transitions that were tried, but not the state of an object that only a guard reads.
- A `leave_by` without `on_leave_by` has no proof.

**Spontaneous transitions.** The proof gives each place and each waiting message a
number. Each spontaneous transition and each delivery of a message makes the sum of these numbers smaller, and it cannot go below zero. So only as
many of them can follow one another as the sum says, whatever the order. Transitions that a deadline causes are not among them, whether an object
or a message has the deadline. A model without such numbers is refused, also when a counter or a guard would end the loop.

## Parts and messages

Each part is proved alone. Then the whole is proved once more with its channels, and with it:

- **Receivable.** From every state with a waiting message, some transitions lead to a receiver that takes this very message, with the values that
  its sender gave it. If the channel has a
  deadline, only the receivers in `on_leave_by` count. This says that it can be received, not that anybody fires the transitions, and nothing
  about time. Conform looks for the transitions by the objects that the message names, so it can miss a way and refuse a good model. It does not
  read some receivers (for example with objects that the message does
  not name), and refuses them if it finds no other way.

Without Lean, `prove` checks how the parts fit:

- For each channel, some run sends a message and some run takes one. An exact calculation shows that the messages can be used up. It leaves
  out guards and values.
- The ids in a message are of objects that the receiving part owns, or a part before it. In a circle of parts, any part of it will do.
- No group of states stays empty for ever and so blocks a channel or all its receivers.

What follows from the model as it is written ends with exit 1. That no run sent or took a message ends with exit 2, and so do messages that
cannot be used up if some transition was never taken, since the calculation has only the transitions that were.

A channel that passes can still be blocked by a guard. These checks do not claim that the system ends.

## Migrations

`conform migrate` proves the new model as `prove` does. Then Lean proves, for every state that keeps the rules of the old model:

1. The changed state keeps every rule of the new model.
2. So does every state that the new model gets to from there.
3. No object is left in a state that is not terminal and that no transition takes objects from.

Limits:

- The third says that a transition exists, not that it is possible for this object. Nothing says that an object can still get to an end.
- The proof starts from the old rules, not from the states that the old system could reach. So it can refuse a safe change.
- Messages that wait, deadlines and times are not in the proof. That a waiting message can be received is proved for a system that began
  empty, not after a change.
- Numbers have no limit in the proof. The engine refuses a value that does not fit.
- A model with a shared place cannot be migrated yet: `migrate` refuses it.
- That the change is the one you meant is not covered.

The server checks the stored data too, since the proof assumes that it keeps the old rules. Before it writes, it checks all objects under
the new model against the rules that are one comparison of an object's own fields. Other rules rest on the proof. A
fault stops the change, and nothing is written. Tests do this against a real Postgres, with several servers and with transitions in flight.

## The engine and the server

They are tested, not proved, against Postgres 17.

- **Each transition** is one transaction. It locks the objects, asks the checker, and writes the result, the messages and the calls to services,
  or nothing. Tests take transitions at the same time, repeat them, and stop the server in between.
- **Checked again at each transition:** places, guards, and `buf.validate` rules that are one comparison of an object's own
  fields. Every other rule rests on the proof, and is not looked at when the system runs.
- **Answers.** Tests call every command of four models with good and bad values, and compare each answer with the checker.
- **Repeated calls.** The same event id gives the same answer and no second transition.
- **The history** is only added to. The database refuses to change or delete it, and a check of the source code forbids it. The owner of the
  tables and a superuser can still switch that off.
- **Replay.** Tests take the history from the beginning and compare the result with the stored places, messages and deadlines. No
  command does this on your database.
- **One model.** The database knows the model of its last transition. A server with another one is refused, and only a proved change moves it on.

Replay uses the same checker as the engine, so it does not see a fault in the checker. It does not check that a receiver
was the first that would accept, that a channel's deadline was kept, that the request of a receiving transition fits its message, or that each
such transition has its message. If two messages of a channel were taken by the same kind of transition, their receipts can be swapped unnoticed.

CI runs the tests on Linux and macOS for each pull request. Every night both run all tests without stored results. A missing Postgres or Lean fails a test.

## The certificate

`certificate.json` has these fields:

| Field | What |
| --- | --- |
| `status` | `proved` for one part, `compositionally_proved` for several |
| `model_hash` | the SHA-256 of the compiled model without its comments, its line numbers and the files that come with Conform, such as `conform/options.proto`; `conform serve` refuses another model |
| `theorems` | each theorem with its meaning, its result and its axioms |
| `structural` | the result of the checks without Lean |
| `weakened` | checks that were left out; must be empty |
| `leaf_certificates` | with several parts: the parts. Each has the hash of the whole, not one of its own |

The server refuses a certificate for another model, without theorems, with one that is not proved or that uses another axiom, or with a
missing part. It also works out from the model which theorems the proof has to have, for each part and for the whole, and refuses a
certificate that lacks one.

**Nobody signs it.** The server checks what the certificate says, not that Lean ran. Whoever can write the file can forge it. Run the proof
yourself, or in a CI that you trust.

## Not covered

- Whether the model says what you meant, and whether the values in a request are true.
- What your services do. A recorded firing does not show that the work was done.
- That something happens: that a caller calls, that an object ends, that a message is received. Only that it can, within the limits above.
- That it can end for each object, and states that no run reached.
- Time: that a deadline is met, how long a transition takes, or how late the server is. A missed `leave_by` without `on_leave_by` is not reported
  by the server.
- That an object that a reference names exists.
- Fields of a request that no rule reads. They are kept in the history.
- Faults in Conform: in reading the model, in its translation for Lean, in the checker that `prove` and the server share, and in the
  server. Faults in Lean, `protoc`, Postgres and the machine.
- Who may fire a transition: the server has no authentication and no TLS.
- Who made a certificate, and changes by somebody who owns the database.
- That objects end after a migration, and that messages from before it can be received.
