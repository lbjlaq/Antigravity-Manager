import fcntl
import http.client
import json
import os
from pathlib import Path
import pwd
import re
import signal
import stat
import sys
import tempfile
import time


class SwitchError(Exception):
    pass


def process_snapshot(home):
    processes = []
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            if entry.stat().st_uid != os.getuid():
                continue
            args = (entry / 'cmdline').read_bytes().decode().split('\0')[:-1]
            if not args:
                continue
            executable = Path(args[0])
            relative = executable.relative_to(home).as_posix()
            hub = relative == '.gemini/bin/agy' and '--hub' in args and (
                '--app_data_dir=antigravity' in args or
                any(args[i:i + 2] == ['--app_data_dir', 'antigravity'] for i in range(len(args)))
            )
            legacy = (relative.startswith(('.antigravity-server/', '.config/Antigravity/',
                                          '.config/Antigravity IDE/')) or
                      relative.startswith('.vscode-server/') and
                      re.search(r'(antigravity|geminicodeassist)', relative, re.I)) and (
                          executable.name.startswith('language_server') or executable.name == 'agy')
            if not hub and not legacy:
                continue
            start = (entry / 'stat').read_text().rsplit(')', 1)[1].split()[19]
            processes.append({'pid': int(entry.name), 'start': start, 'args': args, 'hub': hub})
        except (OSError, ValueError, UnicodeError, IndexError):
            continue
    return processes


def still_owned(process, home):
    return any(p['pid'] == process['pid'] and p['start'] == process['start']
               for p in process_snapshot(home))


def owns_listener(pid, port):
    inodes = set()
    try:
        for fd in Path('/proc', str(pid), 'fd').iterdir():
            link = os.readlink(fd)
            if link.startswith('socket:['):
                inodes.add(link[8:-1])
        for line in Path('/proc/net/tcp').read_text().splitlines()[1:]:
            fields = line.split()
            address, raw_port = fields[1].split(':')
            if (address == '0100007F' and int(raw_port, 16) == port and
                    fields[3] == '0A' and fields[9] in inodes):
                return True
    except (OSError, ValueError, IndexError):
        pass
    return False


def hub_endpoint(home, process):
    args = process['args']
    hub_port = None
    for i, arg in enumerate(args):
        if arg.startswith('--hub-port='):
            hub_port = arg.split('=', 1)[1]
        elif arg == '--hub-port' and i + 1 < len(args):
            hub_port = args[i + 1]
    if not hub_port or not hub_port.isdigit() or not 0 < int(hub_port) < 65536:
        raise SwitchError('hub_metadata_unavailable')
    path = home / '.gemini/antigravity/daemon' / ('hub_' + hub_port + '.json')
    try:
        with path.open() as stream:
            info = os.fstat(stream.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_size > 65536:
                raise SwitchError('hub_metadata_invalid')
            metadata = json.load(stream)
        port = metadata.get('httpPort')
        csrf = metadata.get('csrfToken')
        if (type(port) is not int or not 0 < port < 65536 or
                not isinstance(csrf, str) or not 0 < len(csrf) <= 4096 or
                any(ord(c) < 32 or ord(c) > 126 for c in csrf) or
                metadata.get('pid', process['pid']) != process['pid'] or
                not still_owned(process, home) or not owns_listener(process['pid'], port)):
            raise SwitchError('hub_metadata_invalid')
        return port, csrf
    except (OSError, ValueError, TypeError):
        raise SwitchError('hub_metadata_unavailable') from None


def rpc(endpoint, method, deadline):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise SwitchError('rpc_timeout')
    connection = http.client.HTTPConnection('127.0.0.1', endpoint[0], timeout=min(1.5, remaining))
    try:
        connection.request('POST', '/exa.language_server_pb.LanguageServerService/' + method,
                           body='{}', headers={'Content-Type': 'application/json',
                                               'x-codeium-csrf-token': endpoint[1]})
        response = connection.getresponse()
        body = response.read(1048577)
        if response.status != 200 or len(body) > 1048576:
            raise SwitchError('rpc_failed_' + method)
        value = json.loads(body)
        if not isinstance(value, dict):
            raise SwitchError('rpc_invalid_' + method)
        return value
    except (OSError, ValueError, http.client.HTTPException):
        raise SwitchError('rpc_failed_' + method) from None
    finally:
        connection.close()


def live_email(status):
    user = status.get('userStatus', status.get('user_status', {}))
    if not isinstance(user, dict):
        return None
    email = user.get('email')
    return email.casefold() if isinstance(email, str) else None


def stage_token(gemini, payload):
    fd, name = tempfile.mkstemp(prefix='.jetski-switch-', dir=gemini)
    try:
        with os.fdopen(fd, 'wb') as stream:
            os.fchmod(stream.fileno(), 0o600)
            stream.write(payload)
            stream.flush()
            os.fsync(stream.fileno())
        return Path(name)
    except BaseException:
        os.unlink(name)
        raise


def commit_token(staged, target):
    os.replace(staged, target)
    fd = os.open(target.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def terminate_owned(home, processes, deadline):
    for process in processes:
        if still_owned(process, home):
            os.kill(process['pid'], signal.SIGTERM)
    while any(still_owned(p, home) for p in processes):
        if time.monotonic() >= deadline:
            raise SwitchError('restart_timeout')
        time.sleep(0.05)


def synchronize(home, payload, email):
    home = Path(home).resolve(strict=True)
    if home != Path(pwd.getpwuid(os.getuid()).pw_dir).resolve():
        raise SwitchError('home_owner_mismatch')
    parsed = json.loads(payload)
    if parsed.get('id_token_email', '').casefold() != email.casefold() or not parsed['token']['access_token']:
        raise SwitchError('invalid_payload')
    gemini = home / '.gemini'
    gemini.mkdir(mode=0o700, exist_ok=True)
    if gemini.is_symlink() or gemini.stat().st_uid != os.getuid():
        raise SwitchError('credential_directory_invalid')
    lock_fd = os.open(gemini / '.antigravity-tools-wsl-sync.lock',
                      os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    staged = None
    try:
        lock_deadline = time.monotonic() + 2
        while True:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= lock_deadline:
                    raise SwitchError('sync_busy')
                time.sleep(0.05)
        staged = stage_token(gemini, payload)
        processes = process_snapshot(home)
        hubs = [p for p in processes if p['hub']]
        target = gemini / 'jetski-standalone-oauth-token'
        reason = 'no_live_hub'
        if hubs:
            deadline = time.monotonic() + 8
            try:
                # Multiple hubs share one token file, so deletion cannot be attributed to each logout.
                if len(hubs) != 1:
                    raise SwitchError('multiple_live_hubs')
                if not os.path.lexists(target):
                    raise SwitchError('logout_without_existing_token')
                endpoints = [hub_endpoint(home, p) for p in hubs]
                for process, endpoint in zip(hubs, endpoints):
                    if not still_owned(process, home):
                        raise SwitchError('hub_changed')
                    rpc(endpoint, 'AuthLogout', deadline)
                # Logout deletes asynchronously; never publish the new token before deletion completes.
                deletion_deadline = min(deadline, time.monotonic() + 2)
                while os.path.lexists(target):
                    if time.monotonic() >= deletion_deadline:
                        raise SwitchError('logout_delete_timeout')
                    time.sleep(0.05)
                commit_token(staged, target)
                staged = None
                for process, endpoint in zip(hubs, endpoints):
                    while True:
                        if not still_owned(process, home):
                            raise SwitchError('hub_changed')
                        has_token = rpc(endpoint, 'HasAuthToken', deadline)
                        auth = rpc(endpoint, 'GetAuthStatus', deadline)
                        user = rpc(endpoint, 'GetUserStatus', deadline)
                        if (has_token.get('hasAuthToken', has_token.get('has_auth_token')) is True and
                                auth.get('valid') is True and live_email(user) == email.casefold()):
                            break
                        if time.monotonic() >= deadline:
                            raise SwitchError('account_verification_failed')
                        time.sleep(0.1)
                legacy = [p for p in processes if not p['hub']]
                if legacy:
                    terminate_owned(home, legacy, time.monotonic() + 2)
                return {'method': 'hot', 'hubs': len(hubs), 'legacy_restarts': len(legacy)}
            except (SwitchError, OSError) as error:
                reason = str(error) if isinstance(error, SwitchError) else 'credential_commit_failed'
        if staged is None:
            staged = stage_token(gemini, payload)
        # Stop the old owner before publishing again, so late logout work cannot erase new credentials.
        processes = process_snapshot(home)
        terminate_owned(home, processes, time.monotonic() + 2)
        if process_snapshot(home):
            raise SwitchError('process_respawned_before_commit')
        commit_token(staged, target)
        staged = None
        return {'method': 'restart' if processes else 'written', 'reason': reason,
                'processes': len(processes)}
    finally:
        if staged is not None:
            staged.unlink(missing_ok=True)
        os.close(lock_fd)


def main():
    try:
        request = json.loads(sys.stdin.buffer.read(1048576))
        result = synchronize(request['home'], request['payload'].encode(), request['email'])
        print(json.dumps(result))
    except Exception as error:
        reason = str(error) if isinstance(error, SwitchError) else 'local_sync_failed'
        print(json.dumps({'method': 'failed', 'reason': reason}))
        sys.exit(1)


if __name__ == '__main__':
    main()
