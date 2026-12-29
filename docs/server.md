# The server

`conform serve` runs a proved model on a Postgres database. It checks which transitions are enabled, records each firing and fires automatic transitions.

```sh
conform prove app.proto
conform serve app.conform --db postgres://user@localhost/todo
```

It serves on `127.0.0.1:7400`; `--listen HOST:PORT` changes that. The tables are made at the first start.

**Keep it private.** Version 0.6.3 has no authentication and no TLS: whoever reaches the address can fire every transition. Keep
the default address, or put the server on a private network or behind a proxy that does both. On any other address than a local
one the server prints a warning.

The server does not use TLS to Postgres either. An address with `sslmode=require` fails, and the event data crosses the network in plaintext.
Keep the database on the same machine or on a private network.

## Calls

The commands are the rpcs of your own `.proto`, so callers use the code that gRPC generates from it. The server
answers reflection too:

```console
$ grpcurl -plaintext -d '{"task_id": "milk", "person_id": "ann"}' 127.0.0.1:7400 todo.Todo/Start
{}

$ grpcurl -plaintext -d '{"task_id": "bread", "person_id": "ann"}' 127.0.0.1:7400 todo.Todo/Start
ERROR:
  Code: FailedPrecondition
  Message: Start: ann is busy, not free
```

When several nets are joined in one file, each command is served under the service that declares it: `todo.Todo/Start` and
`notify.Notify/MarkSent`, not under `app`. A command that is renamed with `(conform.method).forward` is served under its new name.

Some rpcs are not commands: one that takes the messages of a channel, one that a deadline takes, one that is
`spontaneous`, and one that a forward renames. They answer `UNIMPLEMENTED` and say why.

**New objects.** If the request has the field that names a new object, the caller chooses its id: a text of 1 to 512 bytes. If
the response has it, Conform makes the id and answers with it.

**Variable arcs.** A repeated id field selects a set of existing objects. A transfer with `all` selects the entire
input place when the transition fires. The history records the selected ids. A retry with the same event id
returns the original answer even if new tokens have since arrived. The event size limit applies to the whole set.

## Event ids

Every firing has an event id, a UUID. Send your own in the metadata `conform-event-id`; without one, the server makes it. Every
answer to a command carries the id, a refusal too.

A call that is repeated with the same id gets the first answer and causes no second firing. So after `UNAVAILABLE` or
`DEADLINE_EXCEEDED`, or when no answer came, the firing may already be recorded: repeat the call with the same id. That needs
an id of your own, since a call that ends at the caller's side brings none back. Another rpc or another request with an id
that is in use is `INVALID_ARGUMENT` and changes nothing. A refused call leaves its id free.

## Status codes

| Code | Why |
|---|---|
| `OK` | the firing is recorded |
| `FAILED_PRECONDITION` | the net refuses the transition; the text says which object is in which state, or which rule is broken, or that a sum would not fit its field |
| `NOT_FOUND` | an object that the request names does not exist |
| `ALREADY_EXISTS` | an object with the new id exists |
| `INVALID_ARGUMENT` | the request is wrong whatever the state: an id missing, too long or named twice, a text with U+0000, a request that is too long, an event id that is no UUID or is in use |
| `UNIMPLEMENTED` | there is no such command |
| `UNAVAILABLE` | the database cannot be reached, or has moved on to another model, or too many calls wait for it; repeat the call with the same event id |
| `DEADLINE_EXCEEDED` | the time that the caller gave is over; repeat the call with the same event id |
| `INTERNAL` | a fault in the server; its log has the reason |

## History

`conform.v1.History` ([`history.proto`](../proto/conform/v1/history.proto)) answers questions about what is recorded.

- `Get` gives an object's state and attributes as they are now. For an object in a shared place, `state` is the place, and `relations` leads
  to the objects that are there with it: from the object in the place's first field to each other one, and from each other one to it.
- `Events` lists firings, the oldest first, 100 at a time (`limit`, at most 1000). `after` is the id of the last event you
  have; `object` leaves only the firings that one object took part in. No firing is missed by reading page after page, even
  while others are being recorded. An object that does not exist has no events. A page also ends before 3 MiB, so that clients
  with the usual limit of 4 MB can read it: only an empty page is the end. The event of a migration
  is the event `conform.migration`, with its time and without objects or a request, since it can be about every object. With
  `object` you get it if it changed that object.

Numbers in `attributes` and `request` are those of the `.proto` fields: a `(conform.field).decimal` field is the integer that is
stored. An integer beyond 2^53 is text, because a `google.protobuf.Struct` cannot hold it.

## What it does by itself

The server delivers messages between nets, fires the transition of a deadline that has passed, and fires `spontaneous` transitions, until
nothing is left to do. Then it waits for a call or the next deadline, a second at most.

A message is written in the same transaction as the transition that sends it, and is taken in the same transaction as the transition it causes. So
if the server is killed between the two, the next one delivers it, once. A message that can never be taken because of
what is in it stays where it is, and the log has one line about it.

A server that is killed just as it takes a deadline can delay that transition by up to 60 seconds: until then the others leave
it alone. The same happens after a deadlock or another error in the database: the transition is tried again after 60 seconds.

Several servers can share a database, for example while a new one replaces an old one.

## Your services

Conform keeps states, the fields that the model uses, and history. Everything else, such as texts, files or sending mail, is the work of your own
services, each with its own database. Tell the server where the service of a net is, once for each net that has one:

```sh
conform serve app.conform --db postgres://user@localhost/todo --service notify=localhost:7500
```

`notify` is the package of the net. The service implements the gRPC service of that `.proto`. For every recorded firing of the net,
whether a caller, a message or a deadline caused it, Conform calls the same rpc on it, with the same request and this metadata:

| Metadata | What |
|---|---|
| `conform-event-id` | the event id of the firing, a UUID |
| `conform-event-time` | its time, such as `2026-12-25T20:15:03.120000Z` |
| `conform-new-FIELD` | the id that Conform made for the response field `FIELD`, in lower case; several values if it made several |

A net without a service is only recorded.

A transition of a joining file can move objects of several nets. It is told to the service of each of those nets, and to that of the
joining file if it has one, as a call of the rpc in the joining file. So such a service implements that rpc too.

A service must not send `conform-event-id` back in the metadata of its answer. Conform's own answers have it, so an answer with
it means that the address is that of a Conform server: it counts as a failure, whatever its code, and the call is made again.

The transitions that the service itself reports are transitions of the net too, so it is also called for them. If there is nothing to do, it
answers with an empty response and `OK`.

Generate the service's code from its own `.proto`, those that it imports, and `conform/options.proto`, which the installer put
into `~/.conform/proto`. In Python, for a `notify.proto` that imports `todo.proto`:

```sh
python3 -m grpc_tools.protoc -I . -I ~/.conform/proto --python_out=. --grpc_python_out=. notify.proto todo.proto conform/options.proto
```

**Conform decides first.** The firing is recorded before the service hears of it, and the caller's answer does not wait for the
service. The service cannot refuse: only `OK` ends the call, and what the response holds is ignored. After any other
answer, `UNIMPLEMENTED` included, or none in 30 seconds, the call is made again after 1 second, then 2, up to 60, without
end. The log has a line with the transition, its objects, the error and the time to the next try, another one when the error changes,
and one when the service takes calls again.

**The same call can come twice**, for example if the server is killed before it has the answer. It has the same event id each time,
so the service must ignore an id that it has seen, and answer `OK`. Store the id in the same transaction as the work. If
the first attempt is still running when the second comes, a unique key on the id makes the second one wait or fail.
Conform cannot stop an attempt that it gave up after 30 seconds. If that one still runs when the second attempt gets its `OK`, the
next transition of the same object can arrive while it runs. So end the work in the service when the call's deadline is over.

**Order.** Calls about one object come in the order of the transitions: a call waits until the service has answered every earlier call
that shares an object with it. Each service has its own order, so one that is down does not hold up another. Calls that share none run in parallel, at most 16 for each service from one server. So an
object that is stuck holds up only the calls that share an object with it.

### Work that can fail

A transition says that something happened, so do not let `Sent` mean "please send". Give the work a transition that starts it, one for success,
one for failure, and a deadline in case nobody reports:

```proto
message Mail {
  enum State {
    UNSPECIFIED = 0;
    SENDING = 1 [(conform.state) = {
      leave_by: "this.since + duration('600s')"
      on_leave_by: "Mails.GiveUp"
    }];
    SENT = 2 [(conform.state).terminal = true];
    FAILED = 3 [(conform.state).terminal = true];
  }
  State state = 1;
  google.protobuf.Timestamp since = 2;
}

service Mails {
  rpc Send(SendRequest) returns (SendResponse) {
    option (conform.method).action = {
      output: "Mail.SENDING"
      set: { field: "mail.since" to: "event.time" }
    };
  }
  rpc Sent(SentRequest) returns (SentResponse) {
    option (conform.method).action = { input: "Mail.SENDING" output: "Mail.SENT" };
  }
  rpc Failed(FailedRequest) returns (FailedResponse) {
    option (conform.method).action = { input: "Mail.SENDING" output: "Mail.FAILED" };
  }
  rpc GiveUp(GiveUpRequest) returns (GiveUpResponse) {
    option (conform.method).action = { input: "Mail.SENDING" output: "Mail.FAILED" };
  }
}
```

The service does the work when `Send` arrives, and reports by calling `Sent` or `Failed` on Conform. It may do so inside its handler
of `Send`. Then it answers `OK`: a failure that is reported is a call that is done. It gets calls for `Sent`, `Failed` and
`GiveUp` too, after it has answered `Send`, so the handler of `Send` must not wait for them.

Give the report an event id that is the same each time, such as a version 5 UUID of the id of `Send`; then a repeated `Send`
does not report twice. A report that comes after the deadline is refused with `FAILED_PRECONDITION`: the mail has failed for
Conform, and the service has to live with it.

### Which transitions have a call

The first server that names a service writes the net's name into the table `service`. From then on every server on
this database writes a call, in the transaction of the transition, for each transition of that net, also a server that was started without
`--service`.

- **Transitions from before that moment are not sent.** The server says at each start how many there are. They are in the
  history (`conform.v1.History/Events`), from which the service can read them.
- **A server that does not name the service does not call it.** At its start it prints a warning with the number of calls that
  wait. They are made as soon as a server runs with `--service`.
- **To take a service away**, stop the servers that name it and delete it in the database:
  `BEGIN; DELETE FROM service WHERE package = 'notify'; DELETE FROM call WHERE package = 'notify'; COMMIT;`. Calls that still wait
  are lost.

The table `call` has the calls that wait, with the number of attempts and the last error. The request in it is stored as the model of
that time wrote it, so a new model is refused while a call waits for an rpc that it does not have, or whose request or response it
changes.

## Another version of the model

A server runs one model, and the database knows whose transitions it has.

- The same model, or an empty database: the server starts.
- A folder from `conform migrate` whose old model is the one in the database: the server applies the proved change in one
  transaction, says so, and starts. Servers with the old model answer `UNAVAILABLE` from then on: stop them.
- Any other model: the server does not start.

## Stop and restart

On SIGTERM or SIGINT the server takes no new calls, finishes the open ones within 10 seconds and ends with exit code 0. Exit code 2
means that it could not start, and the last line says why.
A call to one of your services that is still open is cut off, and the next server makes it again.

If the database goes away, calls answer `UNAVAILABLE` and the server connects again by itself when it is back. At the start it
waits up to a minute for a database that does not accept connections yet. A wrong password or a missing database ends it at once.

A connection whose other end is gone without a word is given up after half a minute. `keepalives_idle`,
`keepalives_interval`, `keepalives_retries` and `tcp_user_timeout` (on Linux only) in the address of the database change that.

## Limits

- A server uses 10 connections to the database, and up to 16 more for each service.
- A service gets 16 calls at the same time. If it lets that many hang, all its calls are slow. Tens of thousands of calls that wait
  for a stuck object slow the others down too: finding the next call takes 0.16 s when 100,000 are in the way.
- Messages that wait for a long time slow down the others and the deadlines. Each delivery tries every waiting message again, from the
  oldest on. With 500 that nothing can take yet, 5 new ones were delivered after 4.6 s; with 2,000, after 18 s, and a deadline was
  taken about every 4 s. The database is then never idle. Up to some tens nobody notices. So let a receiver take a message that is of
  no use any more, or give the channel a deadline.
- 8 calls are decided at the same time in one server, and up to 256 wait. Any more get `UNAVAILABLE` at once.
  A call without a deadline waits as long as a database that is there does not answer, so give each call a deadline.
- A call may have 1 MiB (1048576 bytes), as sent and as the history shows it: the texts of the request, the name, type and id
  of each object in the transition, and some 30 bytes for each value. A message that a transition sends has the same limit, and a transition
  that would send a larger one is refused with `INVALID_ARGUMENT`.
- The database's address, with any password in it, is an argument, so other users of the machine can see it.
- The server is tested, not proved. The tests call every command of four models with good and bad values and compare each
  answer with the checker that the proofs are about.
