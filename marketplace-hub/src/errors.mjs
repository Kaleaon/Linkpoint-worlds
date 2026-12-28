/**
 * Shared coded Error factory for marketplace-hub services and HTTP handlers.
 */

export function codedError(code, message, statusCode, details) {
  const err = new Error(message);
  err.code = code;
  if (statusCode !== undefined) {
    err.statusCode = statusCode;
  }
  if (details !== undefined) {
    err.details = details;
  }
  return err;
}
