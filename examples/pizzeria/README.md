# A pizzeria

This tutorial builds a pizzeria one level at a time. Each level adds detail without multiplying the whole description: the parts keep their own short lists of states and meet only at the messages they send.

You prove every level, break a rule in the kitchen to see what a proof is worth, draw the whole net, run it on Postgres, and connect a Python service that bakes the pizzas.

[Install Conform](../../docs/INSTALL.md). Then get the files of this example and run the commands below in its folder:

```sh
git clone https://github.com/jt05610/conform && cd conform/examples/pizzeria
```

## Level 1: Dinner

Ann gets hungry and has pizza for dinner. Two states, two transitions.

![Level 1: Ann has pizza for dinner](levels/1/net.svg)

```sh
conform prove levels/1/dinner.proto
```

```text
levels/1/dinner.proto is proved.

Analyzed runs of the net (up to 1 object of each type): 3 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  every object is in at most one state at a time

New objects come from:
  Person: Dinner.GetHungry

Wrote levels/1/dinner.conform
```

## Level 2: Order, wait, eat

Now open dinner into ordering, waiting, and eating. The kitchen is still one transition, `MakePizza`.

![Level 2: order, wait, eat](levels/2/net.svg)

```sh
conform prove levels/2/pizzeria.proto
```

```text
levels/2/pizzeria.proto is proved.

Analyzed runs of the net (up to 1 object of each type, up to 1 message in flight in each channel): 8 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  every object is in at most one state at a time
  every dinner.Ordered in flight can still be taken by Kitchen.AddTicket
  every kitchen.PizzaBaked in flight can still be taken by Dinner.Plate

New objects come from:
  Meal: Dinner.Plate
  Person: Dinner.GetHungry
  Ticket: Kitchen.AddTicket

Wrote levels/2/pizzeria.conform
```

Each level is proved on its own. Conform does not check that opening a transition into a detailed part does the same thing as the single transition before it.

## Level 3: The kitchen

Open `MakePizza` into tossing dough, adding sauce, adding cheese, baking, and taking the pizza out. An oven bakes one pizza at a time. Here is the `Bake` action in `kitchen.proto`:

```proto
  rpc Bake(BakeRequest) returns (BakeResponse) {
    option (conform.method).action = {
      input: ["Pizza.TOPPED", "Oven.FREE"]
      output: "Baking"
    };
  }
```

![Level 3: the kitchen](levels/3/net.svg)

```sh
conform prove levels/3/pizzeria.proto
```

```text
levels/3/pizzeria.proto is proved.

Analyzed runs of the net (up to 1 object of each type, up to 1 message in flight in each channel): 15 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  the objects of a token exist
  every object is in at most one state at a time
  each Pizza is with at most one Oven in Baking
  each Oven is with at most one Pizza in Baking
  every shop.Ordered in flight can still be taken by Kitchen.AddTicket
  every kitchen.PizzaBaked in flight can still be taken by Shop.Plate

New objects come from:
  Cheese: Kitchen.Unpack
  Customer: Shop.Order
  Dough: Kitchen.Unpack
  Meal: Shop.Plate
  Oven: Kitchen.TurnOn
  Pizza: Kitchen.Toss
  Sauce: Kitchen.Unpack
  Ticket: Kitchen.AddTicket

Wrote levels/3/pizzeria.conform
```

Now make a mistake. Change `Bake` so the oven stays free:

```sh
sed -i.bak 's/output: "Baking"/output: ["Baking", "Oven.FREE"]/' levels/3/kitchen.proto
```

```text
```

Prove it again:

```sh
conform prove levels/3/pizzeria.proto
```

It exits with status 1 and prints:

```text
levels/3/pizzeria.proto is not proved.
kitchen.proto:107:5: error[not_conserved]: rpc Bake puts `oven` into Baking and FREE at the same time
    help: an object is in one place before firing and in one after it; two objects of one kind need names, as in "Oven.FREE(first)"
```

Restore the file:

```sh
mv levels/3/kitchen.proto.bak levels/3/kitchen.proto
```

```text
```

## Level 4: The store

Ingredients come from a store. Buying a bag emits `store.BagSold`, which tells the kitchen to unpack dough, sauce, and cheese.

![Level 4: the store, the kitchen, and the shop](levels/4/net.svg)

```sh
conform prove levels/4/pizzeria.proto
```

```text
levels/4/pizzeria.proto is proved.

Analyzed runs of the net (up to 1 object of each type, up to 1 message in flight in each channel): 17 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  the objects of a token exist
  every object is in at most one state at a time
  each Pizza is with at most one Oven in Baking
  each Oven is with at most one Pizza in Baking
  every store.BagSold in flight can still be taken by Kitchen.Unpack
  every shop.Ordered in flight can still be taken by Kitchen.AddTicket
  every kitchen.PizzaBaked in flight can still be taken by Shop.Plate

New objects come from:
  Bag: Store.Restock
  Cheese: Kitchen.Unpack
  Customer: Shop.Order
  Dough: Kitchen.Unpack
  Meal: Shop.Plate
  Oven: Kitchen.TurnOn
  Pizza: Kitchen.Toss
  Sauce: Kitchen.Unpack
  Ticket: Kitchen.AddTicket

Wrote levels/4/pizzeria.conform
```

## Level 5: Time and fire

A pizza bakes for 8 minutes (`Ding`), then must leave the oven within 2 minutes (`Burn`). If it burns, the oven catches fire until `Extinguish` puts it out.

![Level 5: deadlines and oven fire](levels/5/net.svg)

```sh
conform prove levels/5/pizzeria.proto
```

```text
levels/5/pizzeria.proto is proved.

Analyzed runs of the net (up to 1 object of each type, up to 1 message in flight in each channel): 22 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  the objects of a token exist
  every object is in at most one state at a time
  each Pizza is with at most one Oven in Baking
  each Oven is with at most one Pizza in Baking
  each Pizza is with at most one Oven in Done
  each Oven is with at most one Pizza in Done
  model invariant Baking_with_oven holds for every Pizza
  model invariant Done_with_oven holds for every Pizza
  every Pizza in state Baking can be taken by an on_leave_by action
  every Pizza in state Done can be taken by an on_leave_by action
  every store.BagSold in flight can still be taken by Kitchen.Unpack
  every shop.Ordered in flight can still be taken by Kitchen.AddTicket
  every kitchen.PizzaBaked in flight can still be taken by Shop.Plate

New objects come from:
  Bag: Store.Restock
  Cheese: Kitchen.Unpack
  Customer: Shop.Order
  Dough: Kitchen.Unpack
  Meal: Shop.Plate
  Oven: Kitchen.TurnOn
  Pizza: Kitchen.Toss
  Sauce: Kitchen.Unpack
  Ticket: Kitchen.AddTicket

Wrote levels/5/pizzeria.conform
```

## Level 6: Giving up and cold meals

In the full model, a waiting customer leaves after 30 minutes and a hot meal goes cold after 20 minutes.

![Level 6: the whole pizzeria](net.svg)

The proof shows that Ann gets *a* pizza; it does not prove that it is *her* pizza.

Draw the model:

```sh
conform draw pizzeria.proto net.dot
```

```text
Wrote net.dot
```

You could also describe the pizzeria as one state machine, with a state for every situation that the whole net can be in. Count them:

```sh
python3 state_machine.py net.dot
```

```text
net: 38 places, 19 transitions
state machine for 1 of each type: 102 states, 224 arrows
state machine for 2 of each type: 3,182 states, 11,620 arrows
state machine for 3 of each type: 51,503 states, 245,862 arrows
```

The net stays the same when there are more objects: only the number of tokens changes. This is the state machine for two of each type. Each dot is a state, and the color goes from blue at the start to red at the end:

![The whole pizzeria as one state machine, for two of each type](state_machine.png)

The counts leave out values and deadlines, and do not tell objects of one type apart. A small state machine for each object is also possible, but then nothing says that `Bake` moves the pizza and the oven together. `conform prove` does not build this state machine. It proves the rules for any number of objects.

Prove it:

```sh
conform prove pizzeria.proto
```

```text
pizzeria.proto is proved.

Analyzed runs of the net (up to 1 object of each type, up to 1 message in flight in each channel): 26 states.

Checked: from every state that an object got to, some run brings one and the same object to an end, without counting on a caller who is faster than Conform, or on Conform being fast. Seen in runs with up to 1 object of each type. This shows that it can happen, not that it can for each object: guards and values, counts, which object a message names, and deadlines can still stop another one.

Proved, for any number of objects:
  the objects of a token exist
  every object is in at most one state at a time
  each Pizza is with at most one Oven in Baking
  each Oven is with at most one Pizza in Baking
  each Pizza is with at most one Oven in Done
  each Oven is with at most one Pizza in Done
  model invariant Baking_with_oven holds for every Pizza
  model invariant Done_with_oven holds for every Pizza
  every Customer in state waiting can be taken by an on_leave_by action
  every Meal in state hot can be taken by an on_leave_by action
  every Pizza in state Baking can be taken by an on_leave_by action
  every Pizza in state Done can be taken by an on_leave_by action
  every store.BagSold in flight can still be taken by Kitchen.Unpack
  every shop.Ordered in flight can still be taken by Kitchen.AddTicket
  every kitchen.PizzaBaked in flight can still be taken by Shop.Plate

New objects come from:
  Bag: Store.Restock
  Cheese: Kitchen.Unpack
  Customer: Shop.Order
  Dough: Kitchen.Unpack
  Meal: Shop.Plate
  Oven: Kitchen.TurnOn
  Pizza: Kitchen.Toss
  Sauce: Kitchen.Unpack
  Ticket: Kitchen.AddTicket

Wrote pizzeria.conform
```

See [Assurance](../../docs/ASSURANCE.md) for what the proof and the net analysis cover.

## Run it

We serve level 4 below so you do not have to wait eight minutes for the oven timer.

You need [Docker](https://docs.docker.com/get-started/get-docker/) for Postgres and [grpcurl](https://github.com/fullstorydev/grpcurl#installation) to call the server. Start Postgres:

```sh
docker run -d --name pizza-db -e POSTGRES_PASSWORD=pizza -p 127.0.0.1:5432:5432 postgres:17
```

Serve the proved model in a second terminal, in this folder:

```sh
conform serve levels/4/pizzeria.conform --db postgres://postgres:pizza@127.0.0.1:5432/postgres --service kitchen=127.0.0.1:7500
```

```text
conform: serving on 127.0.0.1:7400
```

Stock a bag of groceries and take Ann's order. Try ordering twice for `ann`:

```sh
grpcurl -plaintext -d '{"bag_id": "bag1"}' 127.0.0.1:7400 store.Store/Restock
grpcurl -plaintext -d '{"customer_id": "ann"}' 127.0.0.1:7400 shop.Shop/Order
```

```text
{}
{}
```

```sh
grpcurl -plaintext -d '{"customer_id": "ann"}' 127.0.0.1:7400 shop.Shop/Order
```

```text
ERROR:
  Code: AlreadyExists
  Message: Order: there is a Customer ann already
```

The kitchen service is not running yet, so Conform keeps the `AddTicket` call and tries again. `conform serve` prints:

```text
conform: AddTicket of Ticket 8052563d-7ae8-4802-bb58-8e9ce50639c9: cannot reach kitchen at 127.0.0.1:7500: connection refused; next try in 1 s, later ones up to 60 s apart
```

## Connect the kitchen service

[`kitchen.py`](kitchen.py) implements the `Kitchen` service. It records tickets, ingredients, and free ovens in SQLite (keyed by `conform-event-id` so repeated calls apply once), and calls Conform back to toss, sauce, cheese, bake, and take out each pizza.

Set up Python and generate the gRPC stubs:

```sh
python3 -m venv .venv && . .venv/bin/activate && pip install grpcio grpcio-tools
```

```sh
python3 -m grpc_tools.protoc -I levels/4 -I ~/.conform/proto --python_out=. --grpc_python_out=. store.proto shop.proto kitchen.proto conform/options.proto
```

```text
```

Start the kitchen service in a third terminal:

```sh
python3 kitchen.py
```

```text
kitchen is ready
```

`conform serve` prints:

```text
conform: kitchen takes calls again
```

Turn on `oven1`, buy `bag1`, and try buying `bag1` a second time:

```sh
grpcurl -plaintext -d '{"oven_id": "oven1"}' 127.0.0.1:7400 kitchen.Kitchen/TurnOn
```

```text
{}
```

```sh
grpcurl -plaintext -d '{"bag_id": "bag1"}' 127.0.0.1:7400 store.Store/Buy
```

```text
{}
```

```sh
grpcurl -plaintext -d '{"bag_id": "bag1"}' 127.0.0.1:7400 store.Store/Buy
```

```text
ERROR:
  Code: FailedPrecondition
  Message: Buy: bag1 is sold, not shelf
```

`kitchen.py` prints:

```text
baked pizza-1 in oven1
```

List the recorded firings:

```sh
grpcurl -plaintext 127.0.0.1:7400 conform.v1.History/Events | grep '"step"'
```

```text
      "step": "Restock",
      "step": "Order",
      "step": "AddTicket",
      "step": "TurnOn",
      "step": "Buy",
      "step": "Unpack",
      "step": "Toss",
      "step": "AddSauce",
      "step": "AddCheese",
      "step": "Bake",
      "step": "TakeOut",
      "step": "Plate",
```

Ann eats the plated meal:

```sh
MEAL=$(grpcurl -plaintext 127.0.0.1:7400 conform.v1.History/Events | python3 -c 'import json,sys; print(next(o["id"] for e in json.load(sys.stdin)["events"] if e["step"]=="Plate" for o in e["objects"] if o["arc"]=="meal"))') && grpcurl -plaintext -d "{\"customer_id\": \"ann\", \"meal_id\": \"$MEAL\"}" 127.0.0.1:7400 shop.Shop/Eat
```

```text
{}
```

Stop both programs with Ctrl-C, and remove the database with `docker rm -f pizza-db`. [The server](../../docs/server.md) covers event ids, status codes, and retries.

## With Temporal

[Temporal](https://temporal.io) runs programs that take a long time. It keeps track of how far each one got, waits, and tries again after a failure. It works well with Conform, because the two answer different questions:

| | Temporal | Conform |
| --- | --- | --- |
| Question | What does this pizza do next? | Is this transition allowed, given every other pizza and oven? |
| You write | a workflow: the transitions of one pizza, in order | a model: the states, the transitions and the rules of all objects |
| Checked | when it runs, and by your tests | by `conform prove`, before it runs |
| Keeps | the progress of each workflow | the state and the history of each object |
| Does the work | yes, in activities, with timers and retries | no, it records transitions and calls your services |

Temporal can also limit an oven to one pizza on its own, with a worker that takes one activity at a time, or a workflow that hands out a lock. That rule is then in the code, and nothing proves that the code keeps it. With Conform it stays in the model.

[`temporal_kitchen.py`](temporal_kitchen.py) uses both. It does the job of `kitchen.py` with one workflow for each pizza:

```python
@workflow.defn
class MakePizza:
    @workflow.run
    async def run(self, ids: dict[str, str]) -> None:
        async def take(transition: str, *names: str) -> None:
            await workflow.execute_activity(record, args=[transition, {name: ids[name] for name in names}],
                                            start_to_close_timeout=timedelta(seconds=30))

        await take("Toss", "pizza_id", "ticket_id", "dough_id")
        await take("AddSauce", "pizza_id", "sauce_id")
        await take("AddCheese", "pizza_id", "cheese_id")
        await take("Bake", "pizza_id", "oven_id")  # refused while the oven is busy; Temporal tries again
        await workflow.sleep(5)  # the baking
        await take("TakeOut", "pizza_id", "oven_id")
```

The activity `record` calls Conform. Two things make the pair work:

- **A refusal means "not yet".** `Bake` is refused while the oven is busy. The activity fails, and Temporal tries it again until the oven is free. No code hands out the oven. A transition that can never happen would also be tried for ever, so give your own activities a limit.
- **A retry does not repeat a transition.** `record` gives each transition an event id made from the id of the workflow run and the name of the transition. If an answer gets lost and Temporal asks again, Conform gives the first answer.

To try it, stop the programs above and start again with an empty database. You need the [Temporal CLI](https://docs.temporal.io/cli) and its Python package:

```sh
docker rm -f pizza-db
docker run -d --name pizza-db -e POSTGRES_PASSWORD=pizza -p 127.0.0.1:5432:5432 postgres:17
pip install temporalio
```

Start Conform and Temporal, each in its own terminal. Conform needs no `--service` here, since the script asks it for the tickets and ingredients:

```sh
conform serve levels/4/pizzeria.conform --db postgres://postgres:pizza@127.0.0.1:5432/postgres
```

```sh
temporal server start-dev
```

Then bake a pizza for Ann and one for Bob in the same oven:

```sh
python3 temporal_kitchen.py
```

```text
Bake: oven1 is Baking, not free
Bake: oven1 is Baking, not free
Bake: oven1 is Baking, not free
baked pizza-2
baked pizza-1
```

Either pizza may be the first. Remove the database with `docker rm -f pizza-db`.
