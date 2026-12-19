import { parsePayloadToStructured } from '../StructuredPayloadView';

function deepStrictEqual(actual: unknown, expected: unknown): void {
    if (JSON.stringify(actual) !== JSON.stringify(expected)) {
        throw new Error(`expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    }
}

function strictEqual(actual: unknown, expected: unknown): void {
    if (actual !== expected) throw new Error(`expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
}

const call = { id: 'tool_123', type: 'function', function: { name: 'WebFetch', arguments: '{"url":"https://example.test"}' } };
for (const content of [undefined, 'Fetching']) {
    const response = { thinking: 'Need to fetch', thinking_signature: 'sig', content, tool_calls: [call], usage: { output_tokens: 10 } };
    const parsed = parsePayloadToStructured(JSON.stringify(response), true);
    if (!parsed?.isStructured) throw new Error('response is not structured');
    if (parsed.messages.length !== 1) throw new Error('expected one message');
    if (parsed.messages[0].thinking !== 'Need to fetch') throw new Error('missing thinking');
    if (parsed.messages[0].text !== content) throw new Error('incorrect text');
    if (JSON.stringify(parsed.messages[0].toolCalls) !== JSON.stringify([{ id: 'tool_123', name: 'WebFetch', args: '{"url":"https://example.test"}' }])) throw new Error('missing or incorrect tool call');
}

const responses = {
    object: 'response',
    model: 'example-model',
    output: [
        { type: 'reasoning', summary: [{ type: 'summary_text', text: 'Need to inspect' }] },
        { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'Checking' }, { type: 'refusal', refusal: 'Cannot do that' }] },
        { type: 'function_call', id: 'fc_item', call_id: 'call_function', name: 'read_file', arguments: '{"path":"a.ts"}' },
        { type: 'custom_tool_call', id: 'custom_item', call_id: 'call_custom', name: 'apply_patch', input: 'patch contents' },
        { type: 'function_call', id: 'fallback_item', name: 'run', arguments: '{}' },
    ],
    usage: { input_tokens: 12, output_tokens: 8, total_tokens: 20 },
};
const parsedResponses = parsePayloadToStructured(JSON.stringify(responses), true);
strictEqual(parsedResponses?.isStructured, true);
deepStrictEqual(parsedResponses?.messages.map(({ role, text, thinking, toolCalls }) => ({ role, text, thinking, toolCalls })), [
    { role: 'assistant', text: undefined, thinking: 'Need to inspect', toolCalls: undefined },
    { role: 'assistant', text: 'Checking\nCannot do that', thinking: undefined, toolCalls: undefined },
    { role: 'assistant', text: undefined, thinking: undefined, toolCalls: [{ id: 'call_function', name: 'read_file', args: '{"path":"a.ts"}' }] },
    { role: 'assistant', text: undefined, thinking: undefined, toolCalls: [{ id: 'call_custom', name: 'apply_patch', args: 'patch contents' }] },
    { role: 'assistant', text: undefined, thinking: undefined, toolCalls: [{ id: 'fallback_item', name: 'run', args: '{}' }] },
]);
deepStrictEqual(parsedResponses?.usage, { inputTokens: 12, outputTokens: 8, cachedTokens: undefined, totalTokens: 20 });
strictEqual(parsePayloadToStructured(JSON.stringify({ output: [responses.output[2]] }), true)?.messages[0].toolCalls?.[0].name, 'read_file');
strictEqual(parsePayloadToStructured(JSON.stringify({ output: [responses.output[2]] }), false)?.messages.length, 0);

const namespaced = parsePayloadToStructured(JSON.stringify({ object: 'response', output: [
    { type: 'function_call', id: 'fc_item', call_id: 'call_mcp', namespace: 'mcp__node_repl', name: 'js', arguments: '{"code":"1+1"}' },
    { type: 'custom_tool_call', id: 'ctc_item', call_id: 'call_custom', namespace: 'functions', name: 'exec', input: 'pwd' },
    { type: 'function_call', id: 'fc_plain', call_id: 'call_plain', name: 'exec', arguments: '{}' },
    { type: 'function_call', id: 'fc_prefixed', namespace: 'functions', name: 'functions__exec', arguments: '{}' },
    { type: 'function_call', id: 'fc_empty', namespace: '', name: 'exec', arguments: '{}' },
] }), true);
deepStrictEqual(namespaced?.messages.map(message => message.toolCalls?.[0]), [
    { id: 'call_mcp', name: 'mcp__node_repl__js', args: '{"code":"1+1"}' },
    { id: 'call_custom', name: 'functions__exec', args: 'pwd' },
    { id: 'call_plain', name: 'exec', args: '{}' },
    { id: 'fc_prefixed', name: 'functions__exec', args: '{}' },
    { id: 'fc_empty', name: 'exec', args: '{}' },
]);
console.log('structured response tool calls: passed');
