import { createHash } from "node:crypto";
import { readFile, writeFile } from "node:fs/promises";

const sourceSha256 = "c0c3f76d93fa3fd6580652a45618618a220fced18babf65774ed169de0432ad5";

function varint(value) {
  const bytes = [];
  while (value >= 128) {
    bytes.push((value & 127) | 128);
    value >>>= 7;
  }
  return Buffer.from([...bytes, value]);
}

function bytesField(id, value) {
  return Buffer.concat([varint((id << 3) | 2), varint(value.length), value]);
}

function numberField(id, value) {
  return Buffer.concat([varint(id << 3), varint(value)]);
}

// This tool edits the graph of one checksum-verified model. Keep unknown protobuf fields byte-for-byte.
function fields(buffer) {
  let offset = 0;
  const entries = [];
  function readVarint() {
    let value = 0;
    for (let shift = 0; shift < 70 && offset < buffer.length; shift += 7) {
      const byte = buffer[offset++];
      value += (byte & 127) * 2 ** shift;
      if (byte < 128) return value;
    }
    throw new Error("Invalid protobuf varint");
  }
  while (offset < buffer.length) {
    const start = offset;
    const tag = readVarint();
    const id = tag >>> 3;
    const wireType = tag & 7;
    let value;
    if (wireType === 0) readVarint();
    else if (wireType === 1 || wireType === 5) offset += wireType === 1 ? 8 : 4;
    else if (wireType === 2) {
      const length = readVarint();
      value = buffer.subarray(offset, offset + length);
      offset += length;
    } else throw new Error(`Unsupported protobuf wire type ${wireType}`);
    if (offset > buffer.length) throw new Error("Truncated protobuf field");
    entries.push({ id, value, raw: buffer.subarray(start, offset) });
  }
  return entries;
}

function embeddingModel(bytes) {
  // ONNX ModelProto.graph is field 7. GraphProto.node, initializer and output are 1, 5 and 12.
  const model = fields(bytes);
  const graphField = model.find(({ id }) => id === 7);
  const graph = fields(graphField.value);
  const nodes = graph.filter(({ id }) => id === 1);
  const pooling = nodes.findIndex((node) => fields(node.value).some(({ id, value }) => id === 4 && value.toString() === "GlobalAveragePool"));
  if (pooling < 0) throw new Error("MobileNetV2 pooling layer is missing");
  const usedNodes = new Set(nodes.slice(0, pooling + 1));
  const usedInputs = new Set([...usedNodes].flatMap((node) => fields(node.value).filter(({ id }) => id === 1).map(({ value }) => value.toString())));
  const output = fields(nodes[pooling].value).find(({ id }) => id === 2).value;

  // ValueInfoProto for a float32 tensor of shape [batch_size, 1280, 1, 1].
  const dimension = (size) => bytesField(1, typeof size === "number" ? numberField(1, size) : bytesField(2, Buffer.from(size)));
  const shape = Buffer.concat(["batch_size", 1280, 1, 1].map(dimension));
  const tensor = bytesField(1, Buffer.concat([numberField(1, 1), bytesField(2, shape)]));
  const outputInfo = bytesField(12, Buffer.concat([bytesField(1, output), bytesField(2, tensor)]));
  const kept = graph.filter((entry) => {
    if (entry.id === 1) return usedNodes.has(entry);
    if (entry.id === 5) return usedInputs.has(fields(entry.value).find(({ id }) => id === 8).value.toString());
    return entry.id !== 12 && entry.id !== 13;
  });
  const nextGraph = bytesField(7, Buffer.concat([...kept.map(({ raw }) => raw), outputInfo]));
  return Buffer.concat(model.map((entry) => entry === graphField ? nextGraph : entry.raw));
}

const [, , source, destination] = process.argv;
if (!source || !destination) {
  console.error("Usage: node scripts/prepare-model.mjs mobilenetv2-12.onnx mobilenetv2-features.onnx");
  process.exitCode = 1;
} else {
  try {
    const bytes = await readFile(source);
    if (createHash("sha256").update(bytes).digest("hex") !== sourceSha256) {
      throw new Error("Model checksum differs from the supported ONNX Model Zoo MobileNetV2 release");
    }
    await writeFile(destination, embeddingModel(bytes), { flag: "wx" });
    console.log(`Created a 1,280-channel image embedding model at ${destination}`);
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
