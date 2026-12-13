"""Planning-validator checks for the operation receipt examples (CL-596)."""
from __future__ import annotations
import copy
from typing import Callable

Reject = Callable[[str, dict, str], None]


def receipt_errors(examples: dict, reject: Reject) -> list[str]:
    """Check the batch-review and legacy Swift work-authority acceptance examples."""
    errors = []
    batch = examples['batch-review-operation']
    if batch['operation_id'] != batch['data']['id']:
        errors.append('batch-review-operation: acceptance must preserve the operation ID')
    legacy = examples['work-authority-operation']
    if legacy['command_id'] != legacy['data']['command_id']:
        errors.append('work-authority-operation: legacy acceptance must preserve the original command_id')
    for name, operation in (('work-authority-operation', legacy), ('batch-review-operation', batch)):
        for field in ('result', 'claim_token'):
            invalid = copy.deepcopy(operation)
            invalid['data'][field] = 'premature result'
            reject(name, invalid, 'accepted operation with ' + field)
    invalid_revision = copy.deepcopy(batch)
    invalid_revision['data']['revision'] = 0
    reject('batch-review-operation', invalid_revision, 'zero operation revision')
    reject_rust_shapes(legacy, reject)
    return errors


def reject_rust_shapes(legacy: dict, reject: Reject) -> None:
    """The Rust server runs work authority inline, so its accepted envelope is not one."""
    command, operation = legacy['command_id'], legacy['data']['operation_id']
    accepted = {'command_id': command, 'command_outcome': 'accepted', 'operation_id': operation,
                'data': {'id': operation, 'state': 'queued', 'revision': 1}}
    reject('work-authority-operation', accepted, 'Rust-shaped accepted work-authority operation')
    inline = {'command_id': command, 'command_outcome': 'succeeded', 'operation_id': operation,
              'data': {'id': operation}}
    reject('work-authority-operation', inline, 'inline reply with an operation_id')
