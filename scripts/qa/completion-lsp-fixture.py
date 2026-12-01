#!/usr/bin/env python3
"""Deterministic stdio LSP fixture for the isIncomplete re-request check.

completion for prefix "a" returns a TRUNCATED list (isIncomplete=true) that does
not contain "avocado_target". Completion for a longer prefix "av" returns the
full, complete list. A client that ignores isIncomplete and only filters the old
list locally can never show avocado_target. Every request is appended to the log.
"""
import json
from pathlib import Path
import re
import sys
from urllib.parse import unquote, urlparse

log = Path(sys.argv[1])
UNIVERSE = ['alpha_one', 'alpha_two', 'alpha_three', 'alpha_four', 'avocado_target']
TRUNCATE_AT = 3
documents = {}


def send(payload):
    body = json.dumps(payload).encode()
    sys.stdout.buffer.write(b'Content-Length: ' + str(len(body)).encode() + b'\r\n\r\n' + body)
    sys.stdout.buffer.flush()


def record(entry):
    with log.open('a') as stream:
        stream.write(json.dumps(entry) + '\n')


while True:
    headers = {}
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            sys.exit(0)
        if line == b'\r\n':
            break
        key, value = line.decode().split(':', 1)
        headers[key.lower()] = value.strip()
    message = json.loads(sys.stdin.buffer.read(int(headers['content-length'])))
    method = message.get('method')
    params = message.get('params', {})
    if method == 'initialize':
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': {'capabilities': {
            'textDocumentSync': 1,
            'completionProvider': {'resolveProvider': False}}}})
    elif method == 'textDocument/didOpen':
        document = params['textDocument']
        documents[document['uri']] = document.get('text', '')
    elif method == 'textDocument/didChange':
        documents[params['textDocument']['uri']] = params['contentChanges'][-1]['text']
    elif method == 'textDocument/completion':
        text = documents.get(params['textDocument']['uri'], '')
        position = params['position']
        lines = text.split('\n')
        current = lines[position['line']] if position['line'] < len(lines) else ''
        match = re.search(r'[A-Za-z_][A-Za-z0-9_]*$', current[:position['character']])
        prefix = match.group(0) if match else ''
        matches = [item for item in UNIVERSE if item.startswith(prefix)]
        incomplete = len(prefix) < 2
        shown = matches[:TRUNCATE_AT] if incomplete else matches
        record({'method': 'completion', 'prefix': prefix, 'incomplete': incomplete,
                'items': shown, 'trigger_context': params.get('context')})
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': {
            'isIncomplete': incomplete,
            'items': [{'label': item, 'kind': 6, 'insertText': item} for item in shown]}})
    elif method == 'shutdown':
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': None})
    elif method == 'exit':
        sys.exit(0)
    elif 'id' in message and method:
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': None})
