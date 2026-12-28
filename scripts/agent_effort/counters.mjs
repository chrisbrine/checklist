// Convert metadata from an already scoped export. No session discovery or filesystem access.
export function responseEvent({project, ticket, role, model, at, wake_id, run_id, response_id, usage}) {
  const {input_tokens: input, cached_input_tokens: cached, output_tokens: output} = usage
  if (input != null && (!Number.isSafeInteger(input) || input < 0)) throw new Error('Invalid input')
  // Codex includes cached input in input_tokens. Other providers must normalize separately.
  const uncached = input == null || cached == null ? null : input - cached
  return {project, ticket, role, model, at, wake_id, run_id, id: response_id, kind: 'usage', uncached, cached, output}
}
