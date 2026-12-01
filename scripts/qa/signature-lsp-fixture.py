#!/usr/bin/env python3
"""Deterministic stdio LSP fixture for the signature help check.

signatureHelp returns greet(name: str, times: int) with the active parameter set
to the number of commas typed since the last "(" on the caret's line. Every
request is appended to the log with the active parameter it answered.
"""
import json
from pathlib import Path
import sys

log = Path(sys.argv[1])
LABEL = 'greet(name: str, times: int)'
documents = {}


def send(payload):
    body = json.dumps(payload).encode()
    sys.stdout.buffer.write(b'Content-Length: ' + str(len(body)).encode() + b'\r\n\r\n' + body)
    sys.stdout.buffer.flush()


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
            'signatureHelpProvider': {'triggerCharacters': ['(', ',']}}}})
    elif method == 'textDocument/didOpen':
        document = params['textDocument']
        documents[document['uri']] = document.get('text', '')
    elif method == 'textDocument/didChange':
        documents[params['textDocument']['uri']] = params['contentChanges'][-1]['text']
    elif method == 'textDocument/signatureHelp':
        text = documents.get(params['textDocument']['uri'], '')
        position = params['position']
        lines = text.split('\n')
        current = lines[position['line']] if position['line'] < len(lines) else ''
        before = current[:position['character']]
        if '(' not in before or ')' in before[before.rfind('('):]:
            result = None
            active = None
        else:
            active = before[before.rfind('(') + 1:].count(',')
            result = {'signatures': [{'label': LABEL, 'parameters': [
                {'label': 'name: str'}, {'label': 'times: int'}]}],
                'activeSignature': 0, 'activeParameter': active}
        with log.open('a') as stream:
            stream.write(json.dumps({'method': 'signatureHelp', 'before': before, 'active': active}) + '\n')
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': result})
    elif method == 'shutdown':
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': None})
    elif method == 'exit':
        sys.exit(0)
    elif 'id' in message and method:
        send({'jsonrpc': '2.0', 'id': message['id'], 'result': None})
