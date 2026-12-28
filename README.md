# Conform

`conform` aims to make working with distributed systems less like alchemy and
more like chemistry. You model your system as a Petri net, in the same place as
your data model. It provides:

1. an extension of `protobuf` to model the system
2. formal validation of your system design with `Lean 4`, to find broken rules
   and stuck objects before you write any code
3. an engine to maintain order as the system runs. It rejects actions that are
   impossible given the current state of the system. There are no exceptions:
   if your system needs to do something it cannot currently do, you must update
   your system model, and you must validate the updated system model.

`conform` is experimental: the API may change between versions.

## A shared todo list

A person does one task at a time, and a task is done by one person at a time.
A finished task creates a notice.

![The todo app and its notices](docs/todo.svg)

Circles are states and boxes are actions. `Start` needs a task in todo and a
person who is free, and it moves both. The dashed line is a message to another
system, which has its own model.

The model is a `.proto` file. Each `rpc` is an action:

```proto
  rpc Start(StartRequest) returns (StartResponse) {
    option (conform.method).action = {
      input: ["Task.TODO", "Person.FREE"]
      output: ["Task.DOING", "Person.BUSY"]
      guard: "task.person_id == person.id"
      set: { field: "person.doing" to: "person.doing + 1" }
    };
  }
```

## Prove it, and break it

```sh
conform prove todo.proto
```

Now make a mistake: let `Start` leave the person free. `conform` shows the
shortest way to break your system:

```text
todo.proto is not proved.

Found a way to break a rule.

  invariant "Person" fails for Person "person1"

The shortest way there:
  1. Todo.AddPerson(person: person1)                 person1 is free
  2. Todo.AddTask(task: task1, person_id: person1)   task1 is todo
  3. Todo.Start(person: person1, task: task1)        person1 is free, task1 is doing

Counts, for any number of objects, until the owner is at an end:
  Person.doing is the number of its Task objects in doing
```

Without the mistake, `Lean 4` proves the rules for any number of people and
tasks, not just the ones that a test happens to try.

## Run it

`conform serve` runs the model as a `gRPC` server on Postgres. It will not run
a model that you have not proved.

```sh
conform serve app.conform --db postgres://postgres:todo@127.0.0.1:5432/postgres --service notify=127.0.0.1:7500
```

Ann is doing milk, and wants to start bread too:

```sh
grpcurl -plaintext -d '{"task_id": "bread", "person_id": "ann"}' 127.0.0.1:7400 todo.Todo/Start
```

```text
ERROR:
  Code: FailedPrecondition
  Message: Start: ann is busy, not free
```

`conform` decides if an action is allowed, records it, and then calls your
service. Your services do the actual work, and each one keeps its own database.
If a service is down, `conform` tries again until it answers, so the same call
can come twice. It has the same id each time.

## Why I built this

State machines are often the tool of choice when modeling software systems.
While indeed useful for modeling a single system, state machines break down in
usefulness as systems are combined into higher order systems. If you combine
two state machines, you must consider all combinations of states from the two
state machines, leading to exponential growth. This is known as "state
explosion," and is usually what leads teams to abandon state machines.

I wrestled with this while getting my PhD in Pharmaceutical Sciences. I wanted
to automate every instrument in my lab to do my experiments for me. I taught
myself how to write software and was able to control each individual instrument
well. However, my system always failed when I tried to combine systems to
actually do interesting things.

This was until I started to actually model my system like a scientist. If you
ask a chemist to perform a reaction, they will not start with a high level
design template to get approved by more senior chemists; they instead work from
chemical models. Otherwise, they are just doing alchemy.

Rather than read more software books, I instead read books on discrete event
systems to learn how process scientists describe systems at scale. I modeled my
subsystems with Petri nets, which are the superclass of state machines. To
combine two systems into a higher-order system, you only need to join them
where they actually interact, rather than considering all possible combinations
of states. I built [petri](https://github.com/jt05610/petri), which finally
made my systems make sense, and it became a chapter in my dissertation.

`conform` is the spiritual successor to `petri`. It combines my discrete event
system modeling experience with my software engineering experience.

## What it does not do

- It proves that your model keeps your rules, not that they are the right rules.
- It cannot tell whether your services did their work.
- The server is tested, not proved.
- Certificates are not signed. Run the proof yourself or in a CI that you trust.
- There is no authentication and no TLS yet. Keep it on a private network.

[Assurance](docs/ASSURANCE.md) has the details.

## Try it

[Install it](docs/INSTALL.md) on Linux x86_64 or macOS on Apple silicon, then
follow [the pizzeria example](examples/pizzeria/README.md). After that, read how to
write [models](docs/model.md) and how [the server](docs/server.md) works.

Licence: [Apache-2.0](LICENSE).
