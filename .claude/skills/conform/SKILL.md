---
name: conform
description: Use when designing, proving, serving or changing a system with Conform (models of states and transitions in .proto files, proved with Lean, run by `conform serve` on Postgres), or when writing a gRPC service that Conform calls. Covers the four commands, how to model, how to write a service, and known traps.
---

# Building a system with Conform

A model says which states the objects of a system have, and which transitions move them. `conform prove` proves its rules.
`conform serve` decides every transition, records it in Postgres, and calls your gRPC services, which do the work.

The documents are in the repository, https://github.com/jt05610/conform:

- `examples/pizzeria`: a whole system, with a service. Start from a copy of it.
- `docs/model.md`: every option, and the CEL that is allowed. Read its section before you use an option for
  the first time.
- `docs/server.md`: calls, status codes, history, and how services are called.
- `docs/ASSURANCE.md`: what is proved and what is not. Claim no more than it does.

## The four commands

```sh
conform prove app.proto                             # writes app.conform/; exit 0 proved, 1 not proved, 2 not decided or could not run
conform draw app.proto app.svg                      # a picture; .svg and .png need Graphviz, .dot does not
conform serve app.conform --db postgres://... --service notify=127.0.0.1:7500
conform migrate old.conform new.proto change.txtpb  # proves the change of a model that has stored objects
```

Work in this order:

1. Write the model, and draw it. Show the picture to the person who knows the system.
2. Prove it. No service exists yet, so a wrong design costs little.
3. Break each rule on purpose once, and see that `prove` finds it. Otherwise you do not know that the rule says what you mean.
4. Serve it, and fire the transitions with `grpcurl`. Try the ones that must be refused.
5. Write the services.

If several files are joined, give `prove` the file that joins them. `--json` prints the report for a program.

### Reading what `prove` says

- A path to a broken rule is the shortest one. Follow it transition by transition: usually a transition moves an object to the wrong state,
  or leaves one behind.
- "is never reached" and "can never happen" are warnings, and usually a mistake in the model.
- "not proved" without a path means that the search found nothing, but Lean cannot show the rule. Try `--objects 3`. If that
  finds nothing either, the rule probably rests on another fact. Lean proves each rule by itself: say the fact in the same rule, or as a guard.
- Do not weaken a rule to get a proof. Ask the person whose rule it is.

## How to model

**States.** Each object type is a message with one enum of states.

- Two things that progress independently are two objects, not one object with combined states.
- Name a state for what is true (`WAITING`, `SENT`) and a transition for what happened (`MarkSent`). A transition records; it does no work.
- Every type needs a terminal state.
- Put in the model only what decides which transition is allowed: integers, bools, times, and ids of other objects. Texts and files
  belong to a service. A text in a request is kept in the history and passed on to the service.

**Transitions.** Each rpc is a transition. `input` lists the places it takes objects from, `output` those it puts them into.

- Objects that must change together change in one transition. Between two calls, a caller can stop.
- For a single object, use a string id. For a caller-selected set use a repeated string id, which permits the empty set.
  For a nonempty whole-place transfer, omit that id and use `all: "job"` with `input: "Job.QUEUED"`. For a marking-determined exact
  synchronization (possibly empty, usable on callers, channel receivers and spontaneous transitions), omit that id and use
  `select: { var: "picked" where: "picked.order_id == request.order_id" }` (or join a correlation place with a second place via
  `select: { var: "c" }`). If one object belongs to another, keep a reference and compare it in a
  guard, `job.customer_id == customer.id`, so that no caller can name a wrong combination.
- A transition that follows from the states alone is `spontaneous: true`. Do not write a program that watches the state and
  decides: it would be a second model that nobody proves. `prove` refuses spontaneous transitions that can go round for ever.

**Objects that are together.** Ask first whether one object holds the other so that nobody else can use it.

- If so, give them a shared place, a message with `(conform.message).place`: a pizza and an oven in `Baking`. The oven is then
  in no other state, so "one pizza at a time" needs no rule.
- If a pair has status of its own while both objects keep their own states (many-to-many), use `option (conform.message).place = { correlation: true };`.
- If one only belongs to the other, and any number may, keep a `(conform.field).reference`.
- A reference is never empty. "Not there yet" is an object that does not exist yet, not an empty text or a flag.
- A model with a shared place cannot be changed yet once its database has transitions.

**Messages.** Split a system into packages (nets), each with its own objects. A transition sends a message with `emit`, and
`(conform.file).channel` in the file that joins them says which transition takes it.

- One net cannot read the state of another. It may keep the other object's id as a `(conform.field).reference`.
- A channel carries ids, integers and bools, no texts. The receiver's service looks a text up by its id.
- A message may wait, but a way to a receiver must always stay open, or `prove` refuses it. Think of the object that has ended
  meanwhile: give the channel a second receiver for that case.
- If somebody has to know that a message was not taken in time, give the channel a `leave_by` and an `on_leave_by`.

**Deadlines.** `leave_by` of a state or a shared place is a time, such as `this.since + duration('600s')`. `on_leave_by` names
the transition that the server takes then.

- Set the time in the transition that enters the state: `set: { field: "mail.since" to: "event.time" }`.
- A `leave_by` alone does nothing by itself. A missed one is not reported by the server.
- Keep the deadline in the model, not in a service. A service that hangs cannot report that it hangs.
- To notice that something went silent, let each sign of life set the time again. Each sign is a recorded firing, so do not
  send one every second: every N seconds, with a deadline of about 3N.

## How to write a service

A service implements the gRPC service of one net's `.proto`. After each recorded firing of that net, Conform calls the same rpc on it
with the same request. The transition has happened by then: the service cannot refuse it.

1. Generate the code from the net's `.proto`, the files it imports, and `conform/options.proto`. The installer puts the last one
   under `~/.conform/proto`, so that folder is an include path.
2. Read `conform-event-id` in the metadata. Store it as a unique key in the same transaction as the work. If it is there
   already, do not do the work again: the same call can come twice.
3. The id of an object that Conform created is in the metadata `conform-new-FIELD`, such as `conform-new-notice_id`.
4. Report the result by calling a transition on Conform. Send a `conform-event-id` that is the same each time, such as a version 5
   UUID of the id you received, so that a repeated report is one transition.
5. Report again when the call comes again, also if the work was done before: the first report may have been lost.
6. Answer `OK` to end the call. What the response holds is ignored.

Work that can fail needs four transitions in the model: one that starts it, one for success, one for failure, and one for the deadline
if nobody reports. A failure that is reported is a call that is done: answer `OK`. `docs/server.md` has this model in full.

## Traps

- **Implement every rpc of the net, also the ones that only you call.** Conform calls your service for its own report too. An rpc
  that is missing answers `UNIMPLEMENTED`, and Conform calls it again without end. An empty handler that answers `OK` is enough.
- **Do not wait in a handler for a later transition of the same object.** Its call comes only after you have answered this one.
- **Name the service from the first start** with `--service`, even if it does not run yet: its calls wait for it. Transitions from
  before it was first named are never sent.
- **A service that was down gets its calls late.** Conform waits longer after each attempt, up to a minute.
- **A refusal is an answer, not a fault.** `FAILED_PRECONDITION` means that the transition does not fit the state as it is now. Read
  the state with `conform.v1.History/Get`; do not just repeat the call.
- **Repeat a call only with the same event id**, after `UNAVAILABLE` or when no answer came. For that you must have sent an id.
- **A transition taken by Conform comes a moment later.** After `Finish`, the notice may not be in the history yet.
- **Every change is a new model**, except to comments, blank lines and indentation. Another file name is one too; a newer Conform is not. On a database with transitions, the server starts only with the same model or a
  folder from `conform migrate`. Keep the files of each model that ran.
- **Keep the server private.** It has no authentication and no TLS.
- **The database's tables belong to Conform.** Read through `conform.v1.History`, and do not write to the tables. The one
  exception, taking a service away, is in `docs/server.md`.
- `protoc` warns that an import is unused if only a `(conform.field).reference` needs it. Keep the import.
