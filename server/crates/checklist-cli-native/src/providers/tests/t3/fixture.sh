#!/bin/sh
set -eu

if [ "$#" = 1 ] && [ "$1" = --version ]; then
    printf '%s\n' 't3 v0.1.14-nightly.20261201.5580'
    exit 0
fi

[ "$1" = thread ] && [ "$3" = --json ] && [ "$4" = --base-dir ] && [ "$5" = "$PWD" ]
case "$2" in
    start)
        [ "$#" = 11 ] && [ "$6" = --provider ] && [ "$7" = test-codex ] && [ "$8" = --model ] &&
            [ "$9" = test-model ] && [ "${10}" = fixture-project ] && [ "${11}" = - ] || exit 1
        IFS= read -r literal
        [ "$literal" = 'Prompt with literal $(exit 5) and "quotes".' ] || exit 1
        if IFS= read -r extra; then exit 1; fi
        printf '%s\n' '{"threadId":"fixture-thread","projectId":"fixture-project","runId":null}'
        ;;
    show)
        [ "$#" = 8 ] && [ "$6" = --messages ] && [ "$7" = 0 ] && [ "$8" = fixture-thread ] || exit 1
        if IFS= read -r extra; then exit 1; fi
        printf '%s\n' '{"thread":{"threadId":"fixture-thread","projectId":"fixture-project","providerInstanceId":"test-codex","model":"test-model","status":"idle","activeRunId":null},"messages":[],"error":null}'
        ;;
    *)
        exit 1
        ;;
esac
