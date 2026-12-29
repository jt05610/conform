"""The kitchen as Temporal workflows: Temporal runs each pizza, and Conform decides which steps are allowed."""
import asyncio
from concurrent.futures import ThreadPoolExecutor
from datetime import timedelta
import json
import uuid

from temporalio import activity, workflow
from temporalio.client import Client
from temporalio.exceptions import ApplicationError, ApplicationErrorCategory
from temporalio.worker import Worker

with workflow.unsafe.imports_passed_through():
    import grpc
    import kitchen_pb2
    import kitchen_pb2_grpc


@activity.defn
def record(step: str, ids: dict[str, str]) -> None:
    """Takes one step in Conform. A repeated attempt has the same event id, so the step happens once."""
    event_id = str(uuid.uuid5(uuid.NAMESPACE_URL, f"{activity.info().workflow_run_id}/{step}"))
    with grpc.insecure_channel("127.0.0.1:7400") as channel:
        rpc = getattr(kitchen_pb2_grpc.KitchenStub(channel), step)
        try:
            rpc(getattr(kitchen_pb2, step + "Request")(**ids), metadata=[("conform-event-id", event_id)], timeout=10)
        except grpc.RpcError as refused:
            print(refused.details(), flush=True)
            # Benign: Temporal tries again and logs no error.
            raise ApplicationError(refused.details(), category=ApplicationErrorCategory.BENIGN) from None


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


async def call(rpc: str, **request: str) -> dict:
    command = ["grpcurl", "-plaintext", "-d", json.dumps(request), "127.0.0.1:7400", rpc]
    process = await asyncio.create_subprocess_exec(*command, stdout=asyncio.subprocess.PIPE)
    out, _ = await process.communicate()
    if process.returncode:
        raise SystemExit(process.returncode)
    return json.loads(out)


async def made_by(step: str, count: int) -> list[dict[str, str]]:
    """The ids of the objects in the first `count` of these steps, once Conform has taken them."""
    while True:
        events = (await call("conform.v1.History/Events")).get("events", [])
        found = [{f"{o['arc']}_id": o["id"] for o in e["objects"]} for e in events if e["step"] == step]
        if len(found) >= count:
            return found[:count]
        await asyncio.sleep(0.2)


async def main() -> None:
    await call("kitchen.Kitchen/TurnOn", oven_id="oven1")
    for customer, bag in [("ann", "bag1"), ("bob", "bag2")]:
        await call("store.Store/Restock", bag_id=bag)
        await call("store.Store/Buy", bag_id=bag)
        await call("shop.Shop/Order", customer_id=customer)
    tickets, kits = await made_by("AddTicket", 2), await made_by("Unpack", 2)

    temporal = await Client.connect("127.0.0.1:7233")
    with ThreadPoolExecutor() as threads:
        async with Worker(temporal, task_queue="kitchen", workflows=[MakePizza], activities=[record],
                          activity_executor=threads):
            async def make(pizza: str, ticket: dict[str, str], kit: dict[str, str]) -> None:
                ids = ticket | kit | {"pizza_id": pizza, "oven_id": "oven1"}
                await temporal.execute_workflow(MakePizza.run, ids, id=pizza, task_queue="kitchen")
                print(f"baked {pizza}", flush=True)

            await asyncio.gather(*(make(f"pizza-{n}", t, k) for n, (t, k) in enumerate(zip(tickets, kits), 1)))


if __name__ == "__main__":
    asyncio.run(main())
