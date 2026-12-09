"""Transport for the desktop sync client. No mount or local credentials required."""
import json
import sys
import uuid

from samba import NTSTATUSError, ntstatus
from samba.credentials import Credentials
from samba.dcerpc import security
from samba.samba3 import libsmb_samba_internal as smb, param


def transfer():
    # The share is configured per device in the app and validated there.
    action, host, share, folder = sys.argv[1:]
    credentials = Credentials()
    credentials.set_anonymous()
    conn = smb.Conn(host, share, lp=param.get_context(), creds=credentials)
    conn.settimeout(6000)
    path = folder + "\\library.json"

    def read():
        try:
            return conn.loadfile(path)
        except NTSTATUSError as error:
            if error.args[0] in (ntstatus.NT_STATUS_OBJECT_NAME_NOT_FOUND,
                                 ntstatus.NT_STATUS_OBJECT_PATH_NOT_FOUND):
                return None
            raise

    if action == "read":
        data = read()
        if data is not None:
            sys.stdout.buffer.write(data)
        else:
            sys.exit(3)
        return

    assert action == "publish"
    data = sys.stdin.buffer.read()
    snapshot = json.loads(data)
    try:
        conn.mkdir(folder)
    except NTSTATUSError as error:
        if error.args[0] != ntstatus.NT_STATUS_OBJECT_NAME_COLLISION:
            raise
    # An exclusive SMB handle, automatically released on disconnect. A leftover
    # lock FILE is normal; only an open handle prevents another writer.
    try:
        lock = conn.create(folder + "\\sync.lock", DesiredAccess=security.SEC_FILE_READ_DATA,
                           ShareAccess=0, CreateDisposition=smb.FILE_OPEN_IF)
    except NTSTATUSError as error:
        if error.args[0] == ntstatus.NT_STATUS_SHARING_VIOLATION:
            sys.exit(4)
        raise
    tmp = folder + "\\" + uuid.uuid4().hex + ".tmp"
    try:
        old = read()
        revision = json.loads(old)["revision"] if old is not None else None
        if revision != snapshot["parent"]:
            sys.exit(4)
        conn.savefile(tmp, data)
        if conn.loadfile(tmp) != data:
            raise OSError("SMB upload verification failed")
        conn.rename(tmp, path, True)
    finally:
        try:
            conn.unlink(tmp)
        except NTSTATUSError as error:
            if error.args[0] != ntstatus.NT_STATUS_OBJECT_NAME_NOT_FOUND:
                raise
        finally:
            conn.close(lock)


if __name__ == "__main__":
    try:
        transfer()
    except Exception as error:
        sys.exit(str(error))
