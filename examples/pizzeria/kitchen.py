"""The kitchen service: it pairs tickets, ingredients and ovens, and tells Conform each step it takes."""
from concurrent import futures
import signal
import sqlite3
import threading
import uuid

import grpc
import kitchen_pb2
import kitchen_pb2_grpc

conform = kitchen_pb2_grpc.KitchenStub(grpc.insecure_channel("127.0.0.1:7400"))
lock = threading.Lock()
in_flight = set()
db = sqlite3.connect("kitchen.db", check_same_thread=False)
with db:
    db.execute("CREATE TABLE IF NOT EXISTS seen (event_id TEXT PRIMARY KEY)")
    db.execute("CREATE TABLE IF NOT EXISTS ticket (seq INTEGER PRIMARY KEY AUTOINCREMENT, event_id TEXT UNIQUE, id TEXT, used INTEGER DEFAULT 0)")
    db.execute("CREATE TABLE IF NOT EXISTS kit (seq INTEGER PRIMARY KEY AUTOINCREMENT, dough TEXT, sauce TEXT, cheese TEXT, used INTEGER DEFAULT 0)")
    db.execute("CREATE TABLE IF NOT EXISTS oven (id TEXT PRIMARY KEY, busy INTEGER DEFAULT 0)")
    db.execute("CREATE TABLE IF NOT EXISTS job (pizza_id TEXT PRIMARY KEY, seed TEXT, ticket_id TEXT, dough_id TEXT, sauce_id TEXT, cheese_id TEXT, oven_id TEXT)")


def step_id(seed, name):
    return [("conform-event-id", str(uuid.uuid5(uuid.UUID(seed), name)))]


def claim_job():
    with lock, db:
        for row in db.execute("SELECT pizza_id, seed, ticket_id, dough_id, sauce_id, cheese_id, oven_id FROM job"):
            if row[0] not in in_flight:
                in_flight.add(row[0])
                return row
        ticket = db.execute("SELECT seq, event_id, id FROM ticket WHERE used = 0 ORDER BY seq LIMIT 1").fetchone()
        kit = db.execute("SELECT seq, dough, sauce, cheese FROM kit WHERE used = 0 ORDER BY seq LIMIT 1").fetchone()
        oven = db.execute("SELECT id FROM oven WHERE busy = 0 ORDER BY id LIMIT 1").fetchone()
        if not (ticket and kit and oven):
            return None
        t_seq, seed, ticket_id = ticket
        k_seq, dough_id, sauce_id, cheese_id = kit
        (oven_id,) = oven
        pizza_id = f"pizza-{t_seq}"
        db.execute("UPDATE ticket SET used = 1 WHERE seq = ?", (t_seq,))
        db.execute("UPDATE kit SET used = 1 WHERE seq = ?", (k_seq,))
        db.execute("UPDATE oven SET busy = 1 WHERE id = ?", (oven_id,))
        db.execute(
            "INSERT INTO job (pizza_id, seed, ticket_id, dough_id, sauce_id, cheese_id, oven_id) VALUES (?, ?, ?, ?, ?, ?, ?)",
            (pizza_id, seed, ticket_id, dough_id, sauce_id, cheese_id, oven_id),
        )
        in_flight.add(pizza_id)
        return (pizza_id, seed, ticket_id, dough_id, sauce_id, cheese_id, oven_id)


def maybe_bake():
    while True:
        job = claim_job()
        if job is None:
            return
        pizza_id, seed, ticket_id, dough_id, sauce_id, cheese_id, oven_id = job
        try:
            conform.Toss(kitchen_pb2.TossRequest(ticket_id=ticket_id, dough_id=dough_id, pizza_id=pizza_id), metadata=step_id(seed, "Toss"), timeout=10)
            conform.AddSauce(kitchen_pb2.AddSauceRequest(sauce_id=sauce_id, pizza_id=pizza_id), metadata=step_id(seed, "AddSauce"), timeout=10)
            conform.AddCheese(kitchen_pb2.AddCheeseRequest(cheese_id=cheese_id, pizza_id=pizza_id), metadata=step_id(seed, "AddCheese"), timeout=10)
            conform.Bake(kitchen_pb2.BakeRequest(pizza_id=pizza_id, oven_id=oven_id), metadata=step_id(seed, "Bake"), timeout=10)
            conform.TakeOut(kitchen_pb2.TakeOutRequest(pizza_id=pizza_id, oven_id=oven_id), metadata=step_id(seed, "TakeOut"), timeout=10)
            with lock, db:
                db.execute("DELETE FROM job WHERE pizza_id = ?", (pizza_id,))
                db.execute("UPDATE oven SET busy = 0 WHERE id = ?", (oven_id,))
            print(f"baked {pizza_id} in {oven_id}", flush=True)
        finally:
            with lock:
                in_flight.discard(pizza_id)


class Kitchen(kitchen_pb2_grpc.KitchenServicer):
    def Unpack(self, request, context):
        meta = dict(context.invocation_metadata())
        with lock, db:
            if db.execute("INSERT OR IGNORE INTO seen VALUES (?)", (meta["conform-event-id"],)).rowcount:
                db.execute("INSERT INTO kit (dough, sauce, cheese) VALUES (?, ?, ?)",
                           (meta["conform-new-dough_id"], meta["conform-new-sauce_id"], meta["conform-new-cheese_id"]))
        maybe_bake()
        return kitchen_pb2.UnpackResponse()

    def AddTicket(self, request, context):
        meta = dict(context.invocation_metadata())
        with lock, db:
            if db.execute("INSERT OR IGNORE INTO seen VALUES (?)", (meta["conform-event-id"],)).rowcount:
                db.execute("INSERT INTO ticket (event_id, id) VALUES (?, ?)", (meta["conform-event-id"], meta["conform-new-ticket_id"]))
        maybe_bake()
        return kitchen_pb2.AddTicketResponse()

    def TurnOn(self, request, context):
        meta = dict(context.invocation_metadata())
        with lock, db:
            if db.execute("INSERT OR IGNORE INTO seen VALUES (?)", (meta["conform-event-id"],)).rowcount:
                db.execute("INSERT OR IGNORE INTO oven (id) VALUES (?)", (request.oven_id,))
        maybe_bake()
        return kitchen_pb2.TurnOnResponse()

    # Conform tells us about our own steps too, and there is nothing more to do.
    def Toss(self, request, context):
        return kitchen_pb2.TossResponse()

    def AddSauce(self, request, context):
        return kitchen_pb2.AddSauceResponse()

    def AddCheese(self, request, context):
        return kitchen_pb2.AddCheeseResponse()

    def Bake(self, request, context):
        return kitchen_pb2.BakeResponse()

    def TakeOut(self, request, context):
        return kitchen_pb2.TakeOutResponse()

    def TurnOff(self, request, context):
        meta = dict(context.invocation_metadata())
        with lock, db:
            if db.execute("INSERT OR IGNORE INTO seen VALUES (?)", (meta["conform-event-id"],)).rowcount:
                db.execute("DELETE FROM oven WHERE id = ?", (request.oven_id,))
        return kitchen_pb2.TurnOffResponse()


server = grpc.server(futures.ThreadPoolExecutor(max_workers=4))
kitchen_pb2_grpc.add_KitchenServicer_to_server(Kitchen(), server)
server.add_insecure_port("127.0.0.1:7500")
server.start()
print("kitchen is ready", flush=True)
maybe_bake()
signal.signal(signal.SIGINT, lambda *_: server.stop(None))
server.wait_for_termination()
