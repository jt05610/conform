# How to write a model

You have followed [the pizzeria example](../examples/pizzeria/README.md) and now write a model of your own. This page goes through what a model can
say, one subject after another. The table [Every option](#every-option) at the end lists them all. A model is a `.proto` file that imports
`conform/options.proto`. Messages are kinds of objects, enums list their states, and rpcs are steps. The rules and conditions in it are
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

## Places and steps

**States.** An object is a message with an enum field called `state`. Value 0 of the enum is not a state. At least one state is marked
`terminal`: no step moves an object out of it. A step may still take the object there and leave it there, for example to change a field.
If the enum stands outside of the message, its values start with its name: `JOB_STATE_QUEUED` in `JobState`.

**Shared places.** A message with `(conform.message).place` is a place for objects that are together. Each of its fields is the id of one, with
`(conform.field).reference`, and there are at least two. While a job and a machine are in `Running`, neither is in a state of its own, so no
other step can take one of them, and no other job can have the machine. That a machine does one job at a time follows from this, and `prove`
lists it without a rule. In a Petri net with identifiers, what is in such a place is a token that holds a vector of ids.

**Steps.** `input` lists the places that a step takes objects from, and `output` those that it puts them into. `Job.QUEUED` is a state,
`Running` a shared place. A step happens as a whole or not at all.

- Every object in `input` is in `output` too, once: an object is in exactly one place after each step.
- An object that is only in `output` is new. It does not start in a terminal state, unless its kind has no others.
- `"Job.QUEUED | Job.DONE"` in `input` takes the job from whichever of these states it is in. The same text in `output` leaves it there.
- A step that only needs an object, or only sets its fields, has the same place on both sides.

**Ids.** The request has the id of each object that the step takes, in a field with the name of its kind: `job_id` for a `Job`. For a shared
place these are the names of its own fields. If a step takes two objects of one kind, give them names:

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

The two are never the same job. `"Running(job, old)"` names the objects of a shared place, in the order of its fields. Each id is one `string`,
not `optional` and not `repeated`: a step always takes the same number of objects.

If the id of a new object is in the response, Conform makes it; if it is in the request, the caller chooses it.

**Fields.** `set` gives a field of an object a new value: `{ field: "job.tries" to: "job.tries + 1" }`. Repeat it for more fields. Every
expression reads the values from before the step, and a field that no `set` names keeps its value. A step that makes an object sets every field
that the model uses.

Conform keeps the fields of an object that the model reads or sets: whole numbers (`int32`, `int64`, `sint` and `sfixed`, not
unsigned ones), `bool`, times and references. Every field of an object must be set by some step. Texts and other data belong in your own
service. A field of a request that no rule reads is kept in the history and has no other effect. The response can hold only ids of new
objects. With `(conform.field).decimal = 3` the integer counts thousandths. Literals next to it do too: `request.grams > 1500` means 1.5. One
expression has one scale.

**References.** A `string` with `(conform.field).reference = "Machine"` is the id of an object. As a field of an object it says whose it is,
without moving anything: a job that belongs to a customer keeps `customer_id`, and any number of jobs can name the same customer. The step that
makes the object sets the reference, so it is never empty. Something that is not there yet is an object that does not exist yet. That the
object with this id exists is not checked.

An rpc's request and response are two different messages. The names of objects, places, rules and steps are unique in the whole model. If
two parts have a step of the same name, give one another name for the history with `activity`.

## Rules

**About one object.** `(buf.validate.message).cel` is a rule on the object's own fields. Import `buf/validate/validate.proto`, which is
installed with Conform. `prove` shows that it always holds, and the server checks it again at every step if it is a single comparison.

**Proved only.** `(conform.message).invariant` is a rule about one object too, and may read its state. No step is refused for it. It must hold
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
that fact in the same rule, joined with `&&`, or as a `guard` of the step that `prove` names.

**Conditions of one step.** A `guard` must hold for the step to happen. Several must all hold. It reads `request` and the fields of the
objects that the step takes. A guard can also compare a reference with an id: with `guard: "job.customer_id == customer.id"` the caller
cannot name another customer than the job's.

A rule describes what is true, and a guard makes it so. If you take the guard out of `Start`, `prove` shows how a job gets to a fourth try.

### CEL

| Write | For |
| --- | --- |
| `+`, `-`, whole numbers, `x.field`, `request.field` | arithmetic |
| `==` `!=` `<` `<=` `>` `>=`, `&&`, `x.flag`, `!x.flag` | comparisons and `bool` fields |
| <code>&#124;&#124;</code> and `!` | in rules; split a guard into several instead |
| `this.state == Job.State.QUEUED` | a state, in rules |
| `x.owner_id == owner.id` | a reference and the id of an object, in guards |

There is no `*`, `/`, `%`, `?:`, `has`, `all`, `exists`, `filter` or `map`, and there are no texts, floating-point numbers, lists or maps.
`cel_expression` of protovalidate is refused, since it has no `id`.

## Deadlines

`leave_by` says until when objects may stay in a place. `on_leave_by` names the step that Conform takes at that time if they are still there.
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

- The time is a timestamp plus or minus durations, in `h`, `m`, `s` and `ms`. The difference of two times is refused,
  also in `set`. In a state it reads the fields of `this`, in a shared place those of one of the objects. Every step that makes the object
  sets them. `event.time` is the time of the step and stands only in `set`. Rules and guards do not read times.
- Only a change of place meets the deadline. A step that sets `started` anew and leaves the objects there moves it.
- If `on_leave_by` is a list, the steps are tried in that order. `prove` shows that one of them can always be taken.
- Such a step takes what is in the place and nothing else, and makes no objects. If it leaves the objects there, it must set a time field.
  Every place in its `input` must name it. Nobody can call it, and no message can cause it.
- To take another object at a deadline, let the step move this one to a state `DUE`, and take both from there with a
  [step that nobody calls](#steps-that-nobody-calls).
- A `leave_by` alone does nothing by itself. A missed one is not reported by the server.
- [The server](server.md#work-that-can-fail) has a whole example, for work that a service does.

## Steps that nobody calls

With `spontaneous: true` in its action, Conform takes a step itself as soon as it is possible. If `Start` has it, a job starts when a
machine is free, and nobody has to watch. Conform chooses the objects, those that have waited longest first. The step takes at least one
object that exists already, and nothing reads other fields of the request. Nobody can call such a step.

Deadlines come first: while one is over, Conform takes its step before any spontaneous one.

Such steps must come to an end. `prove` looks for a number for each place and message, such that every one of these steps and every
delivery makes the sum smaller. If there is none, the model is refused, and the message names the steps that can go round. A loop that only
a counter or a guard ends is refused too: let it wait for a caller or a deadline.

## Parts and messages

Split a system into parts, one package each. A part has its own objects, and does not know the others. A file above them joins them, with
messages from one to the other, or with places that they share. The
[pizzeria example](../examples/pizzeria/README.md#level-2-order-wait-eat) has two parts.

**Sending.** A part tells others something with a message. A step sends it with `emit`, which sets every field:

```proto
message JobDone {
  string job_id = 1 [(conform.field).reference = "Job"];
}

emit: "jobs.JobDone{job_id: request.job_id}"   // in Finish
```

Its fields are ids, texts, whole numbers and `bool`. An id that Conform makes in the same step cannot be sent: let the caller choose it.
The receiver keeps such an id as a reference, `(conform.field).reference = "jobs.Job"`.

**Joining with messages.** Another file imports the parts. Each `channel` takes a message to a step:

```proto
option (conform.file).channel = {
  from: "jobs.JobDone"
  to: "bills.Bills.AddBill"
  leave_by: "event.time + duration('24h')"
  on_leave_by: "bills.Bills.AddLateBill"
};
```

- The request gets each field of the message that has the same name. The ids have to be there for every object that the step takes. A text of
  that name is refused, since a channel does not deliver texts.
- `to` can be a list, `to: ["bills.Bills.AddBill", "bills.Bills.Ignore"]`, of receivers in one part. They are tried in order, and the first that accepts takes the message. If none does, it
  waits. Receivers in different parts need a channel each; each gets a copy.
- `leave_by` and `on_leave_by` are optional and go together. After that time, and not before, the receivers in `on_leave_by` may take the
  message, and they are tried first.
- A step that receives cannot be called.
- Every message of a part is received by a channel or passed on. To pass it on, declare a message with the same fields in the joining file,
  with `option (conform.message).from = "jobs.JobDone";`.

**Joining with places.** If objects of two parts have to be together, the shared place and the steps around it stand in the joining file.
The part says which of its states others may use:

```proto
IDLE = 1 [(conform.state).interface = true];   // in machines.proto
```

A joining file that imports `jobs.proto` and `machines.proto` can then have the place `Running`, with the references `"jobs.Job"` and
`"machines.Machine"`, and the step `Start` with `input: ["jobs.Job.QUEUED", "machines.Machine.IDLE"]`. Such a file has no objects of its own,
and its steps send no messages.

**Commands.** The rpcs that are steps are the commands. The joined system has all commands of its parts, except the steps that receive. To give one another name, or to join a part
that no channel names, write a service in the joining file:

```proto
service Plant {
  rpc Submit(jobs.AddJobRequest) returns (jobs.AddJobResponse) { option (conform.method).forward = "jobs.Jobs.AddJob"; }
}
```
A joined file can be a part of a larger one. A part belongs to one joining file.

## Changing a model that is in use

**A model with a shared place cannot be changed yet** once its database has steps. `conform migrate` refuses it, since it cannot prove such
a change. You can still start the new model on an empty database.

A changed file is a new model, unless only comments, blank lines or indentation changed. A file with another name is one too.
A newer Conform does not make it one. A database that has steps of the old one needs a proved change. Here `mail.proto` from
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
  If that is past already, the server takes the step at once.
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
2. **Runs.** It works out from the net which steps and states can be reached, and takes runs to them on the server's own checker. It names
   the steps that never happen. A rule that Lean cannot prove gets a search for the shortest run that breaks it, and `prove` prints the
   steps that lead there. `--objects 3` gives it more objects of each kind than the usual 2, and takes longer.
3. **Ways to an end.** From each state that an object got to, some steps should bring it to a terminal state. This shows that it can happen,
   not that it can for each object. [Assurance](ASSURANCE.md#the-ways-to-an-end) has the exceptions.
4. **The proof.** Lean proves the rules for any number of objects. If it fails on a rule and no run was found that breaks it, either a larger run
   breaks it, or it is true for a reason that the rule does not state. Then [say the reason in the same rule](#rules).

A step that never happens and a state that is never reached are warnings, and usually a mistake.

| Exit code | Meaning |
| --- | --- |
| 0 | proved; the folder `jobs.conform` is written |
| 1 | an error in the model, a broken rule with the steps that break it, a rule that Lean could not prove, a state that an object got to and from which, as the model is written, no steps lead to an end, or parts that cannot fit as they are written |
| 2 | not decided, or it could not run: for example Lean is missing, or no run brought an object from some state to an end, though the model has steps that lead there, or only a run did that counts on a fast step, a fast caller or a step out of turn, or no run used some channel |

After 1 and 2 nothing is written, and an older folder stays. `--json` prints the report for a program.

`conform draw jobs.proto` draws the model to `jobs.svg`; name a second file for `.png` or `.dot`. The first two need Graphviz. Look at the
picture before you prove: a missing arrow is easy to see. A circle such as `new Job` is where a kind of object starts: it holds the ids that
no object has yet, and a step that creates an object takes one. A double circle is a terminal state.

A model with errors is drawn too, if the net can be read completely, for example when a step takes an object out of a terminal state. `draw`
prints the errors, and an arrow that is an error itself is red and has its name. After any other error, such as an unknown state, arrows could be
missing, so nothing is drawn. `conform prove` refuses every error.

## Limits

- Conform proves the rules that you wrote, not that they are what you meant.
- A rule says what is always true. That something will happen cannot be written as a rule.
- Numbers are added and compared, not multiplied. Related objects can be counted only with a field that the steps keep. Lean's numbers have no limit. The engine
  refuses a step whose result does not fit the field.
- `prove` can refuse a good model, if the proof needs a reason that it does not find. The proof of a system takes longer the more parts it
  has, since they are proved alone and once more together.

## Every option

| Where | Option | Meaning |
| --- | --- | --- |
| rpc | `(conform.method).action = {...}` | a step. If one rpc of a service has it, all of them need it or `forward`. In it stand: |
| in `action` | `input: ["Job.QUEUED", "Machine.IDLE"]` | the places that it takes objects from; `"Job.QUEUED \| Job.DONE"` for a choice, `"Job.QUEUED(first)"` for a name |
| | `output: "Running"` | the places that it puts them into. An object that is not in `input` is new |
| | `guard: "job.tries < 3"` | a condition; repeat it for more |
| | `set: { field: "job.tries" to: "job.tries + 1" }` | a field that changes; repeat it for more |
| | `emit: "jobs.JobDone{job_id: request.job_id}"` | a message that the step sends; repeat it for more |
| | `activity: "StartJob"` | the step's name in the history, if not that of the rpc |
| | `spontaneous: true` | Conform takes the step by itself |
| rpc | `(conform.method).forward = "jobs.Jobs.AddJob"` | another name for a command of a part |
| enum value | `[(conform.state).terminal = true]` | the object is finished |
| | `[(conform.state).interface = true]` | the steps of a joining file may use the state |
| | `[(conform.state) = { leave_by: "this.since + duration('1h')" on_leave_by: "Mails.GiveUp" }]` | the deadline of the state, and the step at that time; a list for more |
| message | `(conform.message).place = {}` | a shared place. In it can stand `leave_by`, `on_leave_by` and `invariant` |
| | `(conform.message).invariant = "this.tries <= 3"` | a rule about each object. It is proved, and no step is refused for it; repeat it for more |
| | `(conform.message).from = "jobs.JobDone"` | in a joining file: the message of a part that is passed on |
| field | `[(conform.field).decimal = 2]` | the integer counts hundredths; at most 18 |
| | `[(conform.field).reference = "jobs.Job"]` | the text is the id of such an object |
| file | `(conform.file).channel = { from: "jobs.JobDone" to: "bills.Bills.AddBill" }` | takes a message to a step |
| in `channel` | `leave_by: "event.time + duration('24h')"`, `on_leave_by: "bills.Bills.AddLateBill"` | how long the message may wait, and who may take it after that |
| change file | `type: { name: "Mail" state: {...} field: {...} drop_field: "note" }` | see [Changing a model](#changing-a-model-that-is-in-use) |

From protovalidate Conform reads `(buf.validate.message).cel = { id: "name" expression: "..." }`.
