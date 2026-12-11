"""Drop transaction acknowledgments in the isolated, TLS-disabled MariaDB fixture.

The test instance listens on loopback port 53387. Point the test DSN at port 53388.
Only the terminal command names and connection closure are logged.

With --ddl, forward from loopback 53431 to 53429 and close the socket
after the server acknowledges one of the synthetic CREATE TABLE or ALTER TABLE
commands selected below, or after the selected S30 CREATE VIEW.

For ddl_readback_failure and ddl_view_readback_failure the proxy forwards the real CREATE acknowledgment
before closing the session. The client can observe the commit but cannot read
back the new structure over that session.

With --hold-stop-ddl, keep a successful managed_stop_probe DDL reply in the proxy
while the MCP HTTP server drains its database session.

With --hold-table-action-commit, withhold the acknowledged terminal COMMIT of
the disposable V07 table-action fixture until the actor closes the connection.
"""

import argparse
import asyncio
import contextlib

async def packet(reader):
    header = await reader.readexactly(4)
    payload = await reader.readexactly(int.from_bytes(header[:3], 'little'))
    return header, payload

rollback_count = 0
connection_count = 0
parser = argparse.ArgumentParser(description=__doc__)
mode = parser.add_mutually_exclusive_group()
mode.add_argument("--startup", action="store_true")
mode.add_argument("--ddl", action="store_true")
mode.add_argument("--hold-table-action-commit", action="store_true")
parser.add_argument("--upstream-port", type=int)
parser.add_argument("--listen-port", type=int)
parser.add_argument("--hold-stop-ddl", action="store_true")
parser.add_argument("--hold-stop-cancel", action="store_true")
arguments = parser.parse_args()
startup_mode = arguments.startup
ddl_mode = arguments.ddl
upstream_port = arguments.upstream_port or (53429 if ddl_mode else 53387)
listen_port = arguments.listen_port or (53431 if ddl_mode else 53388)


async def relay(incoming, client):
    global connection_count
    connection_count += 1
    case = connection_count
    downstream, upstream = await asyncio.open_connection('127.0.0.1', upstream_port)
    held = None

    async def commands():
        nonlocal held
        while True:
            header, payload = await packet(incoming)
            if startup_mode:
                command = (b'\x03SELECT @@transaction_isolation' if case == 1
                           else b'\x03START TRANSACTION')
                if payload == command:
                    held = 'INIT' if case == 1 else 'BEGIN'
                    print(f'case {case}: forwarded {held}', flush=True)
            elif ddl_mode:
                if payload.startswith(b'\x03CREATE TABLE '):
                    if b'`ddl_ack_unknown`' in payload:
                        held = 'DDL'
                        print('forwarded DDL', flush=True)
                    elif arguments.hold_stop_ddl and b'`native_b`.`managed_stop_probe`' in payload:
                        held = 'STOP_DDL'
                    elif arguments.hold_stop_cancel:
                        for table in ('managed_stop_probe_close', 'managed_stop_probe_quit'):
                            if f'`native_b`.`{table}`'.encode() in payload:
                                held = table
                    elif b'`s29_recovery`.`ddl_readback_failure`' in payload:
                        held = 'DDL_READBACK'
                        print('forwarded synthetic CREATE before readback loss', flush=True)
                    elif b'`ddl_cancel_inflight`' in payload:
                        held = 'DDL_CANCEL'
                        print('forwarded cancellable DDL', flush=True)
                elif payload.startswith(
                    b'\x03ALTER TABLE `s29_schema_driver`.`s29_alter_ack_unknown` ADD COLUMN '
                ):
                    held = 'DDL'
                    print('forwarded synthetic ALTER DDL', flush=True)
                elif payload.startswith(
                    b'\x03CREATE SQL SECURITY INVOKER VIEW `s30_schema_rpc`.`view_ack_unknown` AS\n'
                ):
                    held = 'DDL'
                    print('forwarded synthetic CREATE VIEW', flush=True)
                elif payload == (
                    b'\x03CREATE SQL SECURITY INVOKER VIEW `s29_recovery`.`ddl_view_readback_failure` AS\n'
                    b'SELECT 7 AS `observed_value`'
                ):
                    held = 'DDL_READBACK'
                    print('forwarded synthetic CREATE VIEW before readback loss', flush=True)
                elif arguments.hold_stop_cancel and payload.startswith(b'\x03KILL QUERY '):
                    held = 'STOP_CANCEL'
            elif arguments.hold_table_action_commit:
                if payload == b'\x03COMMIT AND NO CHAIN NO RELEASE':
                    held = 'TABLE_ACTION_COMMIT'
                    print('forwarded synthetic table action COMMIT', flush=True)
            elif payload in (b'\x03COMMIT', b'\x03ROLLBACK'):
                held = payload[1:].decode()
                print(f'forwarded {held}', flush=True)
            upstream.write(header + payload)
            await upstream.drain()

    async def responses():
        global rollback_count
        nonlocal held
        while True:
            header, payload = await packet(downstream)
            if held is None:
                client.write(header + payload)
                await client.drain()
            else:
                if startup_mode:
                    print(f'case {case}: withheld {held} reply packet', flush=True)
                    continue
                if held == 'STOP_CANCEL':
                    print('delaying managed stop KILL QUERY reply', flush=True)
                    await asyncio.sleep(3.25)
                    held = None
                    client.write(header + payload)
                    await client.drain()
                    continue
                assert payload[0] == 0, f'{held} did not receive server OK'
                if held == 'DDL_READBACK':
                    client.write(header + payload)
                    await client.drain()
                    print('forwarded CREATE server OK before closing the structure session', flush=True)
                    client.close()
                    await client.wait_closed()
                    return
                if held == 'STOP_DDL':
                    print('withheld managed stop DDL server OK', flush=True)
                    await asyncio.sleep(10)
                    client.close()
                    return
                if held.startswith('managed_stop_probe_'):
                    print(f'held {held} server OK', flush=True)
                    await asyncio.sleep(15)
                    client.close()
                    return
                print(f'withheld {held} server OK', flush=True)
                if held == 'DDL':
                    client.close()
                    await client.wait_closed()
                    return
                if held == 'ROLLBACK':
                    rollback_count += 1
                    if rollback_count == 2:
                        print('injected disconnect before ROLLBACK acknowledgment', flush=True)
                        client.close()
                        await client.wait_closed()
                        return

    jobs = [asyncio.create_task(commands()), asyncio.create_task(responses())]
    done, waiting = await asyncio.wait(jobs, return_when=asyncio.FIRST_COMPLETED)
    for job in waiting:
        job.cancel()
    await asyncio.gather(*waiting, return_exceptions=True)
    for job in done:
        with contextlib.suppress(asyncio.IncompleteReadError, ConnectionResetError):
            job.result()
    if held:
        prefix = f'case {case}: ' if startup_mode else ''
        print(f'{prefix}closed socket after {held}', flush=True)
    upstream.close()
    client.close()

async def main():
    server = await asyncio.start_server(relay, '127.0.0.1', listen_port)
    async with server:
        await server.serve_forever()

asyncio.run(main())
