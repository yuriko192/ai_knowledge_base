import { apiFetch } from "../auth/request";

export interface ApiFailure {
  status: number;
  message: string;
  code?: string;
  reason?: string;
}

export class ApiError extends Error {
  readonly failure: ApiFailure;

  constructor(failure: ApiFailure) {
    super(failure.message);
    this.failure = failure;
  }
}

export interface LiveState {
  live_hash: string;
  commit_hash: string;
  changed_at: string;
}

export interface DraftView {
  draft_id: string;
  document_id: string | null;
  rel_path: string;
  content: string;
  version: number;
  hash: string;
  session: string;
  live: LiveState;
}

export async function request<T>(url: string, init: RequestInit = {}): Promise<T> {
  const response = await apiFetch(url, init);
  const text = await response.text();
  if (!response.ok) {
    let failure: ApiFailure = { status: response.status, message: `Request failed (${response.status})` };
    try {
      const { error } = JSON.parse(text) as {
        error?: { code?: string; message?: string; details?: { reason?: string } };
      };
      failure = {
        status: response.status,
        message: error?.message ?? failure.message,
        code: error?.code,
        reason: error?.details?.reason,
      };
    } catch {
      // The body is not from the app.
    }
    throw new ApiError(failure);
  }
  return (text ? JSON.parse(text) : undefined) as T;
}

export function json(method: string, body: unknown, signal?: AbortSignal): RequestInit {
  return {
    method,
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
    signal,
  };
}

export function errorMessage(error: unknown): string {
  return error instanceof ApiError ? error.message : "Could not reach the server.";
}
