import fs from "node:fs";
import path from "node:path";
function fail(code, message) {
  const error = new Error(message);
  error.code = code;
  throw error;
}

function boundedString(value, name, maximum = 16000) {
  if (typeof value !== "string" || !value.trim() || value.length > maximum || value.includes("\0")) {
    fail("invalid_task", `${name} must be a nonempty bounded string`);
  }
  return value;
}

function contains(directory, candidate) {
  const relative = path.relative(directory, candidate);
  return relative === "" || (!path.isAbsolute(relative) && relative !== ".." && !relative.startsWith(`..${path.sep}`));
}

function noSymlinks(directory, candidate, allowMissing) {
  let current = directory;
  for (const part of path.relative(directory, candidate).split(path.sep).filter(Boolean)) {
    current = path.join(current, part);
    let stat;
    try {
      stat = fs.lstatSync(current);
    } catch (error) {
      if (error.code === "ENOENT" && allowMissing) return;
      throw error;
    }
    if (stat.isSymbolicLink()) fail("forbidden_path", "Symbolic-link traversal is not allowed");
  }
}

export function checkToolPath(task, toolName, input) {
  const supplied = input?.path ?? (["grep", "find", "ls"].includes(toolName) ? "." : undefined);
  boundedString(supplied, "tool path", 4096);
  if (/[\u00A0\u2000-\u200A\u202F\u205F\u3000]/.test(supplied)) fail("forbidden_path", "Use exact filesystem paths without Unicode-space normalization");
  const candidate = path.resolve(task.workspace, supplied);
  if (!contains(task.workspace, candidate)) fail("forbidden_path", "Tool paths must remain inside the assigned workspace");
  const writes = toolName === "write" || toolName === "edit";
  if (writes && !task.writable_paths.includes(path.relative(task.workspace, candidate).split(path.sep).join("/"))) {
    fail("forbidden_path", "This file is outside the declared writable paths");
  }
  noSymlinks(task.workspace, candidate, toolName === "write");
  return candidate;
}
