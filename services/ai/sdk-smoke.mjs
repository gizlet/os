import assert from "node:assert/strict";
import { writeFile } from "node:fs/promises";
import OpenAI from "openai";

const baseURL = process.env.GIZLET_AI_BASE_URL ?? "http://127.0.0.1:8766/v1";
const apiKey = process.env.GIZLET_AI_TOKEN;
if (!apiKey) throw new Error("Set GIZLET_AI_TOKEN to the local gateway token.");
const client = new OpenAI({ baseURL, apiKey, maxRetries: 0, timeout: 180_000 });

const models = await client.models.list();
for (const id of ["gizlet/chat", "gizlet/speech"]) {
  assert(models.data.some((model) => model.id === id), `Missing ${id}`);
}
console.log("Model aliases available.");

const stream = await client.chat.completions.create({
  model: "gizlet/chat",
  messages: [{ role: "user", content: "Reply with exactly these words: Gizlet AI ready." }],
  stream: true,
});
let text = "";
let finished = false;
for await (const chunk of stream) {
  text += chunk.choices[0]?.delta?.content ?? "";
  finished ||= Boolean(chunk.choices[0]?.finish_reason);
}
assert(text.trim().length > 0 && finished, "Chat stream did not complete.");
console.log("Chat streamed to completion.");

const response = await client.audio.speech.create({
  model: "gizlet/speech",
  input: "Gizlet A I ready.",
  voice: "alloy",
  response_format: "wav",
});
const audio = Buffer.from(await response.arrayBuffer());
assert(audio.length > 44 && audio.toString("ascii", 0, 4) === "RIFF", "Expected WAV audio.");
const output = process.argv[2] ?? "gizlet-ai-check.wav";
await writeFile(output, audio);
console.log(`Speech saved to ${output}.`);
