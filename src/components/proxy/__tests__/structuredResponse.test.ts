import { parsePayloadToStructured } from '../StructuredPayloadView';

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
console.log('structured response tool calls: passed');
