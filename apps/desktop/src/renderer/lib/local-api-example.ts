import { join } from "shlex";
import type { ModelSummary } from "../../shared/contracts";

export type ExampleKind = "chat" | "images" | "transcription" | "embeddings" | "decisions" | "speech" | "rerank";
export type ExampleLanguage = "curl" | "python" | "javascript";

const paths: Record<ExampleKind, string> = {
  chat: "/v1/chat/completions",
  images: "/v1/images/generations",
  transcription: "/v1/audio/transcriptions",
  embeddings: "/v1/embeddings",
  decisions: "/v1/systemone",
  speech: "/v1/audio/speech",
  rerank: "/v1/rerank",
};

// Media models need an explicit output modality, as the Local API routes them.
const outputs = (modality: string) => (model: ModelSummary) => model.outputModalities.includes(modality);
const accepts: Record<ExampleKind, (model: ModelSummary) => boolean> = {
  chat: (model) => model.supportedEndpoints?.includes(paths.chat) ?? true,
  images: outputs("image"),
  transcription: outputs("transcription"),
  embeddings: outputs("embeddings"),
  decisions: outputs("decisions"),
  speech: (model) => outputs("speech")(model) && (model.supportedEndpoints?.includes(paths.speech) ?? false),
  rerank: (model) => outputs("rerank")(model) && (model.supportedEndpoints?.includes(paths.rerank) ?? false),
};

/** The catalog models an example of this kind can call. */
export function exampleModels(kind: ExampleKind, models: ModelSummary[]): ModelSummary[] {
  return models.filter(accepts[kind]);
}

const imagePrompt = "A watercolor lighthouse at dawn";
const embeddingInput = "Private AI Proxy keeps requests verified";
const audioFile = "audio.wav";
// cURL saves the base64 response instead of printing it. The SDK examples name
// the image by its bytes, since a provider may return JPEG whatever was asked.
const imageResponse = "image.json";
const speechResponse = "speech.mp3";
const rerankQuery = "What is private inference?";
const rerankDocuments = ["Private inference runs in a verified environment.", "A recipe for sourdough bread."];

export function localApiExample(kind: ExampleKind, language: ExampleLanguage, endpoint: string, model: string, apiKey?: string): string {
  const url = new URL(paths[kind], endpoint);
  if (url.protocol !== "http:" && url.protocol !== "https:") throw new Error("Invalid Local API endpoint");
  const body = kind === "chat"
    ? { model, messages: [{ role: "user", content: "Hello" }] }
    : kind === "images"
      ? { model, prompt: imagePrompt, n: 1, size: "512x512" }
      : kind === "embeddings"
        ? { model, input: embeddingInput }
        : kind === "speech"
          ? { model, input: "Hello from the Local API", voice: "alloy", response_format: "mp3" }
          : kind === "rerank"
            ? { model, query: rerankQuery, documents: rerankDocuments }
        : { model, state: { ticket: "App crashes on login after update" }, questions: { bug: { type: "noul", instructions: "Is this a bug report?" } } };
  const payload = JSON.stringify(body, null, 2);
  if (language === "curl") {
    return [
      `${join(["curl", "--fail-with-body", "--max-time", "60", "--request", "POST", url.toString()])} \\`,
      // Without a key, the shell supplies it from PAP_API_KEY or stops with the hint.
      apiKey ? `  ${join(["--header", `Authorization: Bearer ${apiKey}`])} \\` : '  --header "Authorization: Bearer ${PAP_API_KEY:?Set PAP_API_KEY to your local client key}" \\',
      ...kind === "transcription"
        // --form-string keeps the model id literal; curl would read ;type= or @ in --form.
        ? [`  ${join(["--form", `file=@${audioFile}`])} \\`, `  ${join(["--form-string", `model=${model}`])} \\`, `  ${join(["--form-string", "response_format=json"])}`]
        : [`  ${join(["--header", "Content-Type: application/json"])} \\`, ...kind === "images" ? [`  ${join(["--output", imageResponse])} \\`] : [], ...kind === "speech" ? [`  ${join(["--output", speechResponse])} \\`] : [], "  --data @- <<'JSON'", payload, "JSON"],
    ].join("\n");
  }
  const key = JSON.stringify(apiKey ?? "LOCAL_API_KEY");
  if (kind === "decisions") {
    // The TypeSafe SDKs take the API root and append /v1/systemone themselves.
    const baseUrl = JSON.stringify(url.origin);
    if (language === "python") return `# pip install typesafe-sdk\nfrom typesafe_sdk import Noul, TypeSafeClient\n\nwith TypeSafeClient(\n    api_key=${key},\n    base_url=${baseUrl},\n) as client:\n    response = client.system_one(\n        model=${JSON.stringify(model)},\n        state={"ticket": "App crashes on login after update"},\n        questions={"bug": Noul(instructions="Is this a bug report?")},\n    )\nprint(response.nouls["bug"].noul)`;
    return `// npm install @typesafe-ai/sdk\nimport { noul, TypeSafeClient } from "@typesafe-ai/sdk";\n\nconst client = new TypeSafeClient({\n  baseURL: ${baseUrl},\n  apiKey: ${key},\n});\n\nconst response = await client.systemOne({\n  model: ${JSON.stringify(model)},\n  state: { ticket: "App crashes on login after update" },\n  questions: { bug: noul("Is this a bug report?") },\n});\nconsole.log(response.answers.bug.noul);`;
  }
  const baseUrl = JSON.stringify(new URL("/v1", endpoint).toString());
  const name = JSON.stringify(model);
  if (language === "python") {
    const client = `from openai import OpenAI\n\nclient = OpenAI(\n    api_key=${key},\n    base_url=${baseUrl},\n)\n\n`;
    if (kind === "images") return `import base64\n\n${client}response = client.images.generate(\n    model=${name},\n    prompt=${JSON.stringify(imagePrompt)},\n    n=1,\n    size="512x512",\n)\ndata = base64.b64decode(response.data[0].b64_json)\nname = "image.png" if data.startswith(b"\\x89PNG\\r\\n\\x1a\\n") else "image.jpg"\nwith open(name, "wb") as image:\n    image.write(data)\nprint("Saved", name)`;
    if (kind === "embeddings") return `${client}response = client.embeddings.create(\n    model=${name},\n    input=${JSON.stringify(embeddingInput)},\n)\nprint(len(response.data[0].embedding), "dimensions")`;
    if (kind === "transcription") return `${client}with open("${audioFile}", "rb") as audio:\n    transcription = client.audio.transcriptions.create(\n        model=${name},\n        file=audio,\n        response_format="json",\n    )\nprint(transcription.text)`;
    if (kind === "speech") return `${client}with client.audio.speech.with_streaming_response.create(\n    model=${name},\n    voice="alloy",\n    input="Hello from the Local API",\n    response_format="mp3",\n) as response:\n    response.stream_to_file("${speechResponse}")\nprint("Saved", "${speechResponse}")`;
    if (kind === "rerank") return `import requests\n\nresponse = requests.post(\n    ${JSON.stringify(new URL(paths.rerank, endpoint).toString())},\n    headers={"Authorization": "Bearer " + ${key}},\n    json=${payload},\n)\nresponse.raise_for_status()\nprint(response.json()["results"])`;
    return `${client}response = client.chat.completions.create(\n    model=${name},\n    messages=[{"role": "user", "content": "Hello"}],\n)\nprint(response.choices[0].message.content)`;
  }
  const client = `import OpenAI from "openai";\n\nconst client = new OpenAI({\n  baseURL: ${baseUrl},\n  apiKey: ${key},\n});\n\n`;
  if (kind === "images") return `import { writeFile } from "node:fs/promises";\n${client}const response = await client.images.generate(${payload});\nconst data = Buffer.from(response.data[0].b64_json, "base64");\nconst name = data.subarray(0, 8).equals(Buffer.from("89504e470d0a1a0a", "hex")) ? "image.png" : "image.jpg";\nawait writeFile(name, data);\nconsole.log("Saved", name);`;
  if (kind === "embeddings") return `${client}const response = await client.embeddings.create(${payload});\nconsole.log(response.data[0].embedding.length, "dimensions");`;
  if (kind === "transcription") return `import fs from "node:fs";\n${client}const transcription = await client.audio.transcriptions.create({\n  model: ${name},\n  file: fs.createReadStream("${audioFile}"),\n  response_format: "json",\n});\nconsole.log(transcription.text);`;
  if (kind === "speech") return `import { writeFile } from "node:fs/promises";\n${client}const speech = await client.audio.speech.create({\n  model: ${name},\n  voice: "alloy",\n  input: "Hello from the Local API",\n  response_format: "mp3",\n});\nawait writeFile("${speechResponse}", Buffer.from(await speech.arrayBuffer()));\nconsole.log("Saved", "${speechResponse}");`;
  if (kind === "rerank") return `const response = await fetch(${JSON.stringify(new URL(paths.rerank, endpoint).toString())}, {\n  method: "POST",\n  headers: { "Authorization": "Bearer " + ${key}, "Content-Type": "application/json" },\n  body: JSON.stringify(${payload}),\n});\nif (!response.ok) throw new Error(await response.text());\nconsole.log(await response.json());`;
  return `${client}const response = await client.chat.completions.create(${payload});\nconsole.log(response.choices[0].message.content);`;
}
