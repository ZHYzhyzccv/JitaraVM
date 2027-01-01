#!/usr/bin/env python3
"""Lexical delimiter-balance check for Rust sources (not a Rust parser/compiler)."""
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
PAIRS = {')': '(', ']': '[', '}': '{'}

def raw_string_start(text: str, i: int):
    # r###"..."### or br###"..."###
    start = i
    if text.startswith('br', i):
        i += 2
    elif text.startswith('r', i):
        i += 1
    else:
        return None
    hashes = 0
    while i < len(text) and text[i] == '#':
        hashes += 1
        i += 1
    if i < len(text) and text[i] == '"':
        return start, i + 1, hashes
    return None

def check(path: Path):
    text = path.read_text(encoding='utf-8')
    stack = []
    i = 0
    state = 'normal'
    block_depth = 0
    while i < len(text):
        ch = text[i]
        if state == 'line':
            if ch == '\n': state = 'normal'
            i += 1; continue
        if state == 'block':
            if text.startswith('/*', i): block_depth += 1; i += 2; continue
            if text.startswith('*/', i):
                block_depth -= 1; i += 2
                if block_depth == 0: state = 'normal'
                continue
            i += 1; continue
        if state == 'string' or state == 'byte_string':
            if ch == '\\': i += 2; continue
            if ch == '"': state = 'normal'
            i += 1; continue
        if text.startswith('//', i): state = 'line'; i += 2; continue
        if text.startswith('/*', i): state = 'block'; block_depth = 1; i += 2; continue
        raw = raw_string_start(text, i)
        if raw:
            _, body_start, hashes = raw
            terminator = '"' + ('#' * hashes)
            end = text.find(terminator, body_start)
            if end < 0: return False, f'unterminated raw string near byte {i}'
            i = end + len(terminator); continue
        if text.startswith('b"', i): state = 'byte_string'; i += 2; continue
        if ch == '"': state = 'string'; i += 1; continue
        # Skip a character literal only when a closing quote is present. A
        # lifetime such as 'a or 'static is therefore left as ordinary text.
        if ch == "'":
            if i + 2 < len(text) and text[i + 2] == "'":
                i += 3; continue
            if i + 3 < len(text) and text[i + 1] == '\\' and text[i + 3] == "'":
                i += 4; continue
        if ch in '([{':
            stack.append((ch, i))
        elif ch in ')]}':
            if not stack or stack[-1][0] != PAIRS[ch]:
                return False, f'unmatched {ch!r} near byte {i}'
            stack.pop()
        i += 1
    if state in ('string', 'byte_string', 'block'):
        return False, f'unterminated lexical state {state}'
    if stack:
        return False, f'unclosed {stack[-1][0]!r} near byte {stack[-1][1]}'
    return True, ''

files = sorted((ROOT / 'native/src').glob('*.rs'))
failed = []
for path in files:
    ok, detail = check(path)
    print(('PASS' if ok else 'FAIL') + f' {path.relative_to(ROOT)}' + (f' ({detail})' if detail else ''))
    if not ok: failed.append(path)
print(f'Rust lexical delimiter checks: {len(files)-len(failed)}/{len(files)} passed')
print('Scope: lexical delimiter balance only; not a Rust parser, type-checker or test runner.')
sys.exit(1 if failed else 0)
