# How to write a model

You have followed [the pizzeria example](../examples/pizzeria/README.md) and now write a model of your own. This page goes through what a model can
say, one subject after another. The table [Every option](#every-option) at the end lists them all. A model is a `.proto` file that imports
`conform/options.proto`. Messages are kinds of objects, enums list their states, and rpcs are transitions. The rules and conditions in it are
written in [CEL](https://cel.dev), of which Conform takes a [small part](#cel).

## A complete example

Jobs run on machines. A machine does one job at a time. A job that is stopped may start again, three times at most.

```proto
syntax = "proto3";
package jobs;
import "buf/validate/validate.proto";
import "conform/options.proto";

message Job {
  enum State {
    UNSPECIFIED = 0;  // not a state
    QUEUED = 1;
    DONE = 2 [(conform.state).terminal = true];
    FAILED = 3 [(conform.state).terminal = true];
  }
  option (buf.validate.message).cel = { id: "three_tries" expression: "this.tries <= 3" };
  State state = 1;
  int64 tries = 2;
}
message Machine {
  enum State {
    UNSPECIFIED = 0;
    IDLE = 1;
    RETIRED = 2 [(conform.state).terminal = true];
  }
  State state = 1;
}
// A job on a machine. Neither can be anywhere else at the same time.
message Running {
  option (conform.message).place = {};
  string job_id = 1 [(conform.field).reference = "Job"];
  string machine_id = 2 [(conform.field).reference = "Machine"];
}

service Jobs {
  rpc AddJob(AddJobRequest) returns (AddJobResponse) {
    option (conform.method).action = { output: "Job.QUEUED" set: { field: "job.tries" to: "0" } };
  }
  rpc AddMachine(AddMachineRequest) returns (AddMachineResponse) {
    option (conform.method).action = { output: "Machine.IDLE" };
  }
  rpc Start(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      input: ["Job.QUEUED", "Machine.IDLE"]
      output: "Running"
      guard: "job.tries < 3"
      set: { field: "job.tries" to: "job.tries + 1" }
    };
  }
  rpc Finish(FinishRequest) returns (FinishResponse) {
    option (conform.method).action = { input: "Running" output: ["Job.DONE", "Machine.IDLE"] };
  }
  rpc Retry(RetryRequest) returns (RetryResponse) {
    option (conform.method).action = { input: "Running" output: ["Job.QUEUED", "Machine.IDLE"] };
  }
  rpc GiveUp(GiveUpRequest) returns (GiveUpResponse) {
    option (conform.method).action = { input: "Job.QUEUED" output: "Job.FAILED" };
  }
  rpc Retire(RetireRequest) returns (RetireResponse) {
    option (conform.method).action = { input: "Machine.IDLE" output: "Machine.RETIRED" };
  }
}

message AddJobRequest {}
message AddJobResponse { string job_id = 1; }         // Conform makes the id
message AddMachineRequest { string machine_id = 1; }  // the caller chooses it
message AddMachineResponse {}
message StartRequest { string job_id = 1; string machine_id = 2; }
message StartResponse {}
message FinishRequest { string job_id = 1; string machine_id = 2; }
message FinishResponse {}
message RetryRequest { string job_id = 1; string machine_id = 2; }
message RetryResponse {}
message GiveUpRequest { string job_id = 1; }
message GiveUpResponse {}
message RetireRequest { string machine_id = 1; }
message RetireResponse {}
```

`conform prove jobs.proto` proves it. The later sections change this example or add to it.

## Places and transitions

**States.** An object is a message with an enum field called `state`. Value 0 of the enum is not a state. At least one state is marked
`terminal`: no transition moves an object out of it. A transition may still take the object there and leave it there, for example to change a field.
If the enum stands outside of the message, its values start with its name: `JOB_STATE_QUEUED` in `JobState`.

**Shared places.** A message with `(conform.message).place` is a place for objects that are together. Each of its fields is the id of one, with
`(conform.field).reference`, and there are at least two. While a job and a machine are in `Running`, neither is in a state of its own, so no
other transition can take one of them, and no other job can have the machine. That a machine does one job at a time follows from this, and `prove`
lists it without a rule. In a Petri net with identifiers, what is in such a place is a token that holds a vector of ids.

With `option (conform.message).place = { correlation: true };`, a binary place is a **correlation place**: its tokens are pairs of ids
(such as `Assigned(order_id, courier_id)` and `Delivered(order_id, courier_id)`) that do not replace their objects' own states. An object
stays in its own lifecycle state and may appear in several correlation tokens at once. This follows the correlation set pattern of
[Gianola, Montali and Winkler, *Object-centric Processes with Structured Data and Exact Synchronization*](https://arxiv.org/abs/2505.15409)
(DOPIDs, Example 4). Correlation places cannot carry `leave_by`, `on_leave_by` or `invariant`.

**Transitions.** A transition is enabled when its input tokens are present and its guards hold. A firing is one occurrence of the transition. `input` lists the places that a transition takes objects from, and `output` those that it puts them into. `Job.QUEUED` is a state,
`Running` a shared place. A transition happens as a whole or not at all.

- Every object in `input` is in `output` too, once: an object is in exactly one place after each firing.
- An object that is only in `output` is new. It does not start in a terminal state, unless its kind has no others.
- `"Job.QUEUED | Job.DONE"` in `input` takes the job from whichever of these states it is in. The same text in `output` leaves it there.
- A transition that only needs an object, or only sets its fields, has the same place on both sides.

**Ids.** The request has the id of each object that the transition takes, in a field with the name of its kind: `job_id` for a `Job`. For a shared
place these are the names of its own fields. If a transition takes two objects of one kind, give them names:

```proto
rpc Merge(MergeRequest) returns (MergeResponse) {
  option (conform.method).action = {
    input: ["Job.QUEUED(first)", "Job.QUEUED(second)"]
    output: ["Job.QUEUED(first)", "Job.FAILED(second)"]
  };
}
message MergeRequest { string first_id = 1; string second_id = 2; }
message MergeResponse {}
```

The two are never the same job. `"Running(job, old)"` names the objects of a shared place, in the order of its fields. A scalar `string` id binds exactly one object.

**Variable arcs.** A caller can bind a set (possibly empty) of distinct objects with a request field such as
`repeated string job_id = 1;`. For `input: "Job.QUEUED" output: "Job.DONE"`, one firing moves every selected
job or leaves the entire marking unchanged. This follows the variable binding of
[van der Aalst and Berti, *Discovering Object-Centric Petri Nets*](https://www.vdaalst.com/publications/p1163.pdf#page=17)
in Definition 5.4. Conform uses named variables so distinct roles can have the same object type.

To bind the entire input place, omit `job_id` and write
`input: "Job.QUEUED" all: "job" output: "Job.DONE"`. This is a **transfer arc** with a nonempty source, as in
[Definition 3.4.1 of the TUM Petri nets exercises](https://archive.model.in.tum.de/um/courses/petri/SS2015/exercises/ex3.pdf#page=2).
The transfer moves all tokens to one output while retaining each object's identity.
See also [Abdulla, Delzanno and Van Begin, §7](https://user.it.uu.se/~parosha/publications/papers/ic11.pdf#page=29)
for the general transfer operation. Conform spells this restriction `all`.
The name in `all` is the arc variable, so `Job.QUEUED(j)` uses `all: "j"`. The set covers the whole place across
all callers. Both forms apply to existing objects in unary places on caller-driven transitions. A guard that
reads an individual object needs a scalar binding.

**Exact synchronization (`select`).** To bind every matching token of an input place — determined by the marking rather than chosen by a
caller, and possibly empty — omit its request field and write `select`:

```proto
rpc DropAll(DropAllRequest) returns (DropAllResponse) {
  option (conform.method).action = {
    input: ["Item.PICKED(picked)", "Item.PACKED(packed)"]
    output: ["Item.DROPPED(picked)", "Item.DROPPED(packed)"]
    select: { var: "picked" where: "picked.order_id == request.order_id" }
    select: { var: "packed" where: "packed.order_id == request.order_id" }
  };
}
```

- **Reference join (`where`).** `where` equates a reference attribute on `var` with a request reference field (`request.order_id`), a
  scalar-bound object's id (`order.id`), or a reference field of a scalar-bound object (`other.order_id`) targeting the same kind of object.
- **Correlation join.** On a correlation place, a `select` variable can appear on one component keyed by a scalar component and optionally on
  a second input place (such as `input: ["Assigned(order, c)", "Courier.ON_SHIFT(c)"] output: ["Delivered(order, c)", "Courier.ON_SHIFT(c)"]`
  with `select: { var: "c" }`). The binding is every object present in all of those input flows (and satisfying `where`, if given).
- **Maximal, possibly empty, atomic.** Following the `=`-template inscriptions of
  [Gianola, Montali and Winkler, arXiv:2505.15409](https://arxiv.org/abs/2505.15409) (Definition 6) and
  [van der Aalst and Berti, arXiv:2010.02047](https://arxiv.org/abs/2010.02047) (Definition 5.4), every matching token moves in one atomic
  firing; zero matches leaves the transition enabled and moves nothing on that arc.
- **Same place and bulk `set`.** Taking and returning the same place on both sides applies each `set` to every bound object.
- **Callers, channel receivers and spontaneous transitions.** Because no caller supplies the ids, `select` works on caller-driven
  transitions, channel receivers (including receivers that touch correlation places), and `spontaneous: true` transitions (together with at
  least one scalar input).

If the id of a new object is in the response, Conform makes it; if it is in the request, the caller chooses it.

**Fields.** `set` gives a field of an object a new value: `{ field: "job.tries" to: "job.tries + 1" }`. Repeat it for more fields. Every
expression reads the values from before the transition, and a field that no `set` names keeps its value. A transition that makes an object sets every field
that the model uses.

Conform keeps the fields of an object that the model reads or sets: whole numbers (`int32`, `int64`, `sint` and `sfixed`, not
unsigned ones), `bool`, times and references. Every field of an object must be set by some transition. Texts and other data belong in your own
service. A field of a request that no rule reads is kept in the history and has no other effect. The response can hold only ids of new
objects. With `(conform.field).decimal = 3` the integer counts thousandths. Literals next to it do too: `request.grams > 1500` means 1.5. One
expression has one scale.

**References.** A `string` with `(conform.field).reference = "Machine"` is the id of an object. As a field of an object it says whose it is,
without moving anything: a job that belongs to a customer keeps `customer_id`, and any number of jobs can name the same customer. The transition that
makes the object sets the reference, so it is never empty. Something that is not there yet is an object that does not exist yet. That the
object with this id exists is not checked.

An rpc's request and response are two different messages. The names of objects, places, rules and transitions are unique in the whole model. If
two parts have a transition of the same name, give one another name for the history with `activity`.

## Rules

**About one object.** `(buf.validate.message).cel` is a rule on the object's own fields. Import `buf/validate/validate.proto`, which is
installed with Conform. `prove` shows that it always holds, and the server checks it again at every transition if it is a single comparison.

**Proved only.** `(conform.message).invariant` is a rule about one object too, and may read its state. No transition is refused for it. It must hold
in every state that the system can get to, or `prove` does not pass. Here a person counts the tasks that they are doing:

```proto
option (conform.message).invariant =
    "(this.state == Person.State.BUSY && this.doing == 1) || (this.state != Person.State.BUSY && this.doing == 0)";
```

**About a shared place.** `invariant` in `place` says what is true of the objects as long as they are there. Each part between `&&` reads the
fields of one object:

```proto
option (conform.message).place = { invariant: "job.tries <= 3" };
```

**One rule at a time.** Lean proves each rule by itself and does not use the others for it. If a rule is true only because of another fact, say
that fact in the same rule, joined with `&&`, or as a `guard` of the transition that `prove` names.

**Conditions of one transition.** A `guard` must hold for the transition to happen. Several must all hold. It reads `request` and the fields of the
objects that the transition takes. A guard can also compare a reference with an id: with `guard: "job.customer_id == customer.id"` the caller
cannot name another customer than the job's.

It can also join objects that hold the same reference, without taking the object named by that reference:
`guard: "left.order_id == right.order_id"` allows the firing only when both objects name the same order. Both fields must
refer to the same kind of object.

This is a small, direct form of identifier-based synchronization used in object-centric Petri nets. Those formalisms allow
more object relations and synchronization patterns than Conform's guard language; see Gianola, Montali and Winkler,
[*Object-Centric Conformance Alignments with Synchronization*](https://arxiv.org/abs/2312.08537).

A rule describes what is true, and a guard makes it so. If you take the guard out of `Start`, `prove` shows how a job gets to a fourth try.

### CEL

| Write | For |
| --- | --- |
| `+`, `-`, whole numbers, `x.field`, `request.field` | arithmetic |
| `==` `!=` `<` `<=` `>` `>=`, `&&`, `x.flag`, `!x.flag` | comparisons and `bool` fields |
| <code>&#124;&#124;</code> and `!` | in rules; split a guard into several instead |
| `this.state == Job.State.QUEUED` | a state, in rules |
| `x.owner_id == owner.id` | a reference and the id of an object, in guards |
| `x.owner_id == y.owner_id` | two references to the same kind of object, in guards |
| timestamps and durations | `==`, `!=`, `<`, `<=`, `>` and `>=` in guards; timestamp/duration arithmetic |

There is no `*`, `/`, `%`, `?:`, `has`, `all`, `exists`, `filter` or `map`, and there are no texts, floating-point numbers, lists or maps.
`cel_expression` of protovalidate is refused, since it has no `id`.

## Deadlines

`leave_by` says until when objects may stay in a place. `on_leave_by` names the transition that Conform takes at that time if they are still there.
A shared place has them in `place`, a state in `(conform.state)`:

```proto
message Running {
  option (conform.message).place = {
    leave_by: "job.started + duration('1h')"
    on_leave_by: "Jobs.TimeOut"
  };
  string job_id = 1 [(conform.field).reference = "Job"];
  string machine_id = 2 [(conform.field).reference = "Machine"];
}

// a field of Job; AddJob and Start set it: { field: "job.started" to: "event.time" }
google.protobuf.Timestamp started = 3;

rpc TimeOut(TimeOutRequest) returns (TimeOutResponse) {
  option (conform.method).action = { input: "Running" output: ["Job.FAILED", "Machine.IDLE"] };
}
```

- Time fields are `google.protobuf.Timestamp` and `google.protobuf.Duration`. Guards can compare them and can compare
  `event.time` with a timestamp field, for example `guard: "event.time > job.started + duration('1m')"`. A timestamp is
  a point; a duration is a fixed span. CEL defines timestamp/duration ordering and arithmetic
  ([CEL arithmetic](https://github.com/cel-expr/cel-spec/blob/master/doc/langdef.md#arithmetic-operators),
  [CEL ordering](https://github.com/cel-expr/cel-spec/blob/master/doc/langdef.md#ordering),
  [protobuf well-known types](https://protobuf.dev/reference/protobuf/google.protobuf/#timestamp)).
- This follows the colored Petri net pattern: a guard is evaluated for the selected binding and can refuse a firing
  ([Gómez et al., “Profiling the publish/subscribe paradigm for automated analysis using colored Petri nets,” 2019](https://link.springer.com/article/10.1007/s10270-019-00716-1)). Conform keeps this narrower: timestamps and durations are
  millisecond integer values for its checker and proof; it does not implement timed tokens or the full timed colored Petri net semantics.
- Conform evaluates time at whole-millisecond precision. Duration literals use whole milliseconds in `h`, `m`, `s`
  and `ms`; timestamp inputs are floored to milliseconds. The difference of two timestamps is refused, also in `set`.
  In a state it reads the fields of `this`, in a shared place those of one of the objects. Every transition that makes
  the object sets them. `event.time` is the firing's time and can be read in a `set` or an action guard.
- Only a change of place meets the deadline. A transition that sets `started` anew and leaves the objects there moves it.
- If `on_leave_by` is a list, the transitions are tried in that order. `prove` shows that one of them can always be taken.
- Such a transition takes what is in the place and nothing else, and makes no objects. If it leaves the objects there, it must set a time field.
  Every place in its `input` must name it. Nobody can call it, and no message can cause it.
- To take another object at a deadline, let the transition move this one to a state `DUE`, and take both from there with a
  [transition that nobody calls](#transitions-that-nobody-calls).
- A `leave_by` alone does nothing by itself. A missed one is not reported by the server.
- [The server](server.md#work-that-can-fail) has a whole example, for work that a service does.

## Transitions that nobody calls

With `spontaneous: true` in its action, Conform fires a transition itself as soon as it is possible. If `Start` has it, a job starts when a
machine is free, and nobody has to watch. Conform chooses the objects, those that have waited longest first. The transition takes at least one
object that exists already, and nothing reads other fields of the request. Nobody can call such a transition.

Deadlines come first: while one is over, Conform takes its transition before any spontaneous one.

Such transitions must come to an end. `prove` looks for a number for each place and message, such that every one of these transitions and every
delivery makes the sum smaller. If there is none, the model is refused, and the message names the transitions that can go round. A loop that only
a counter or a guard ends is refused too: let it wait for a caller or a deadline.

## Parts and messages

Split a system into parts, one package each. A part has its own objects, and does not know the others. A file above them joins them, with
messages from one to the other, or with places that they share. The
[pizzeria example](../examples/pizzeria/README.md#level-2-order-wait-eat) has two parts.

**Sending.** A part tells others something with a message. A transition sends it with `emit`, which sets every field:

```proto
message JobDone {
  string job_id = 1 [(conform.field).reference = "Job"];
}

emit: "jobs.JobDone{job_id: request.job_id}"   // in Finish
```

Its fields are ids, texts, whole numbers and `bool`. An id that Conform makes in the same transition cannot be sent: let the caller choose it.
The receiver keeps such an id as a reference, `(conform.field).reference = "jobs.Job"`.

**Joining with messages.** Another file imports the parts. Each `channel` takes a message to a transition:

```proto
option (conform.file).channel = {
  from: "jobs.JobDone"
  to: "bills.Bills.AddBill"
  leave_by: "event.time + duration('24h')"
  on_leave_by: "bills.Bills.AddLateBill"
};
```

- The request gets each field of the message that has the same name. The ids have to be there for every object that the transition takes. A text of
  that name is refused, since a channel does not deliver texts.
- By default, `to` can be a list, `to: ["bills.Bills.AddBill", "bills.Bills.Ignore"]`, of receivers in one part. They are tried in order, and the first that accepts takes the message. If none does, it
  waits. With `fan_out: true`, each receiver gets its own channel and a copy of the message, an AND-split (parallel split) in workflow-pattern terms: each copy can be received independently. Fan-out cannot be combined with `leave_by` or `on_leave_by` yet. [van der Aalst et al., “Workflow Patterns”](https://pure.tue.nl/ws/files/2053121/613310.pdf#page=6) define the parallel split as one control thread splitting into parallel threads.
- `leave_by` and `on_leave_by` are optional and go together. After that time, and not before, the receivers in `on_leave_by` may take the
  message, and they are tried first.
- A transition that receives cannot be called.
- Every message of a part is received by a channel or passed on. To pass it on, declare a message with the same fields in the joining file,
  with `option (conform.message).from = "jobs.JobDone";`.

**Joining with places.** If objects of two parts have to be together, the shared place and the transitions around it stand in the joining file.
The part says which of its states others may use:

```proto
IDLE = 1 [(conform.state).interface = true];   // in machines.proto
```

A joining file that imports `jobs.proto` and `machines.proto` can then have the place `Running`, with the references `"jobs.Job"` and
`"machines.Machine"`, and the transition `Start` with `input: ["jobs.Job.QUEUED", "machines.Machine.IDLE"]`. Such a file has no objects of its own,
and its transitions send no messages.

**Commands.** The rpcs that are transitions are the commands. The joined system has all commands of its parts, except the transitions that receive. To give one another name, or to join a part
that no channel names, write a service in the joining file:

```proto
service Plant {
  rpc Submit(jobs.AddJobRequest) returns (jobs.AddJobResponse) { option (conform.method).forward = "jobs.Jobs.AddJob"; }
}
```
A joined file can be a part of a larger one. A part belongs to one joining file.

## Changing a model that is in use

**A model with a shared place cannot be changed yet** once its database has transitions. `conform migrate` refuses it, since it cannot prove such
a change. You can still start the new model on an empty database.

A changed file is a new model, unless only comments, blank lines or indentation changed. A file with another name is one too.
A newer Conform does not make it one. A database that has transitions of the old one needs a proved change. Here `mail.proto` from
[The server](server.md#work-that-can-fail) changes: the state `failed` gets the name `given_up`, and mails get a priority:

```
type {
  name: "Mail"
  state { from: "failed" to: "given_up" }
  field { name: "priority" value: "0" }
}
```

```sh
mv mail.conform old.conform
conform migrate old.conform mail.proto change.txtpb
```

This writes `mail.conform` with the change in it, and `conform serve` applies it at its next start. `conform prove` afterwards writes the
folder without the change. Keep each version of the `.proto` and its folder. A database that is several versions behind gets them one after
another: serve each in order.

- **Nothing to write** for states, fields and references that keep their names, and for new kinds of objects. A state that
  is gone needs a `state` line.
- **New fields** need a `field` line: a number, `true` or `false`, or a sum of old fields such as `old.tries + 1`. `old` is the object
  before the change; only fields that a rule of the old model reads can be used. Here `*` with a constant is allowed. If the `decimal`
  changes, write the line too: from 2 to 3 it is `old.grams * 10`. A smaller scale is refused.
- **New time fields** need a `field` line too. A new timestamp takes `event.time`, which is the time of the change, or an old timestamp such
  as `old.placed_at`. A new duration can only take an old duration. If there is none, add no new field: write a constant such as
  `duration("1h")` in the rule that would read it. An object in a state that has a deadline now gets the one that follows from its fields.
  If that is past already, the server fires the transition at once.
- **Fields that are gone** need `drop_field: "tries"` in the `type`, unless a `field` line reads them.

These cannot be changed: the name of a kind of object, the type of a field, and what a reference names. A kind of object cannot be removed. One that is there
already cannot get a new reference, since the stored objects have none: put it into a new kind of object.

`serve` refuses the change, and changes nothing, if stored objects break a rule that the engine checks. It also refuses it while something
waits that the new model would read in another way: a message in a channel, if anything in the declaration of the message, the receivers or
the deadline of the channel differs, or a call to a service, if anything in the declaration of its request or response differs. A field with
another name, number or `decimal` is enough. The error says what waits and what differs. Let the old server deliver it first. There is no way back but another change. [Assurance](ASSURANCE.md#migrations) says what is proved.

## What `prove` looks at

1. **The model.** Errors have the file and the line. `-I DIR` adds a folder for imports. If the system has several parts, give the file that
   joins them.
2. **Runs.** It works out from the net which transitions and states can be reached, and takes runs to them on the server's own checker. It names
   the transitions that never happen. A rule that Lean cannot prove gets a search for the shortest run that breaks it, and `prove` prints the
   transitions that lead there. `--objects 3` gives it more objects of each kind than the usual 2, and takes longer.
3. **Ways to an end.** From each state that an object got to, some transitions should bring it to a terminal state. This shows that it can happen,
   not that it can for each object. [Assurance](ASSURANCE.md#the-ways-to-an-end) has the exceptions.
4. **The proof.** Lean proves the rules for any number of objects. If it fails on a rule and no run was found that breaks it, either a larger run
   breaks it, or it is true for a reason that the rule does not state. Then [say the reason in the same rule](#rules).

A transition that never happens and a state that is never reached are warnings, and usually a mistake.

| Exit code | Meaning |
| --- | --- |
| 0 | proved; the folder `jobs.conform` is written |
| 1 | an error in the model, a broken rule with the transitions that break it, a rule that Lean could not prove, a state that an object got to and from which, as the model is written, no transitions lead to an end, or parts that cannot fit as they are written |
| 2 | not decided, or it could not run: for example Lean is missing, or no run brought an object from some state to an end, though the model has transitions that lead there, or only a run did that counts on a fast transition, a fast caller or a transition out of turn, or no run used some channel |

After 1 and 2 nothing is written, and an older folder stays. `--json` prints the report for a program.

`conform draw jobs.proto` draws the model to `jobs.svg`; name a second file for `.png` or `.dot`. The first two need Graphviz. Look at the
picture before you prove: a missing arrow is easy to see. A circle such as `new Job` is where a kind of object starts: it holds the ids that
no object has yet, and a transition that creates an object takes one. A double circle is a terminal state.

When one object may come from several states, the drawing shows separate copies of the transition for those exclusive choices.
Above 64 combinations, the drawing summarizes the alternatives on one transition marked `XOR`. A set that may contain objects from
several states stays on one transition. Its arc label gives the total number taken across those states. This follows the
exclusive-choice versus parallel-split distinction in [van der Aalst et al., “Workflow Patterns”](https://pure.tue.nl/ws/files/2053121/613310.pdf#page=6).
Arc labels are multiplicities: `All` means the whole place, and `0..*` means any number; colored-net arc inscriptions similarly denote a token
or multiset selected for a firing ([Gómez et al., “Profiling the publish/subscribe paradigm for automated analysis using colored Petri nets”](https://link.springer.com/article/10.1007/s10270-019-00716-1)).

A model with errors is drawn too, if the net can be read completely, for example when a transition takes an object out of a terminal state. `draw`
prints the errors, and an arrow that is an error itself is red and has its name. After any other error, such as an unknown state, arrows could be
missing, so nothing is drawn. `conform prove` refuses every error.

## Limits

- Conform proves the rules that you wrote, not that they are what you meant.
- A rule says what is always true. That something will happen cannot be written as a rule.
- Numbers are added and compared, not multiplied. Related objects can be counted only with a field that the transitions keep. Lean's numbers have no limit. The engine
  refuses a transition whose result does not fit the field.
- `prove` can refuse a good model, if the proof needs a reason that it does not find. The proof of a system takes longer the more parts it
  has, since they are proved alone and once more together.

## Every option

| Where | Option | Meaning |
| --- | --- | --- |
| rpc | `(conform.method).action = {...}` | a transition. If one rpc of a service has it, all of them need it or `forward`. In it stand: |
| in `action` | `input: ["Job.QUEUED", "Machine.IDLE"]` | the places that it takes objects from; `"Job.QUEUED \| Job.DONE"` for a choice, `"Job.QUEUED(first)"` for a name |
| | `all: "job"` | transfer the entire nonempty unary input place bound to `job` |
| | `select: { var: "picked" where: "picked.order_id == request.order_id" }` | bind every matching token (possibly none) by reference equality and/or correlation-place join |
| | `output: "Running"` | the places that it puts them into. An object that is not in `input` is new |
| | `guard: "job.tries < 3"` | a condition; repeat it for more |
| | `set: { field: "job.tries" to: "job.tries + 1" }` | a field that changes; repeat it for more |
| | `emit: "jobs.JobDone{job_id: request.job_id}"` | a message that the transition sends; repeat it for more |
| | `activity: "StartJob"` | the transition's name in the history, if not that of the rpc |
| | `spontaneous: true` | Conform fires the transition by itself |
| rpc | `(conform.method).forward = "jobs.Jobs.AddJob"` | another name for a command of a part |
| enum value | `[(conform.state).terminal = true]` | the object is finished |
| | `[(conform.state).interface = true]` | the transitions of a joining file may use the state |
| | `[(conform.state) = { leave_by: "this.since + duration('1h')" on_leave_by: "Mails.GiveUp" }]` | the deadline of the state, and the transition at that time; a list for more |
| message | `(conform.message).place = {}` | a shared place. In it can stand `leave_by`, `on_leave_by`, `invariant` and `correlation` |
| | `(conform.message).invariant = "this.tries <= 3"` | a rule about each object. It is proved, and no transition is refused for it; repeat it for more |
| | `(conform.message).from = "jobs.JobDone"` | in a joining file: the message of a part that is passed on |
| field | `[(conform.field).decimal = 2]` | the integer counts hundredths; at most 18 |
| | `[(conform.field).reference = "jobs.Job"]` | the text is the id of such an object |
| file | `(conform.file).channel = { from: "jobs.JobDone" to: "bills.Bills.AddBill" }` | takes a message to a transition |
| in `channel` | `fan_out: true` | give each receiver its own channel and a copy of the message |
| in `channel` | `leave_by: "event.time + duration('24h')"`, `on_leave_by: "bills.Bills.AddLateBill"` | how long the message may wait, and who may take it after that |
| change file | `type: { name: "Mail" state: {...} field: {...} drop_field: "note" }` | see [Changing a model](#changing-a-model-that-is-in-use) |

From protovalidate Conform reads `(buf.validate.message).cel = { id: "name" expression: "..." }`.
