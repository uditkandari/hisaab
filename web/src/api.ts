import { newIdempotencyKey } from "./money";
import {
  ApiClientError,
  type DevSessionResp,
  type ExpenseListItem,
  type GroupBalancesResp,
  type GroupSummary,
  type ProblemDetails,
} from "./types";

const API_BASE =
  (import.meta.env.VITE_API_BASE_URL as string | undefined) ?? "http://localhost:3000";

async function request<T>(
  path: string,
  options: {
    method?: string;
    token?: string | null;
    body?: unknown;
    idempotencyKey?: string;
    ifMatch?: string;
  } = {},
): Promise<{ data: T; headers: Headers }> {
  const headers: Record<string, string> = {};
  if (options.token) {
    headers["Authorization"] = `Bearer ${options.token}`;
  }
  if (options.body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  if (options.idempotencyKey) {
    headers["Idempotency-Key"] = options.idempotencyKey;
  }
  if (options.ifMatch) {
    headers["If-Match"] = options.ifMatch;
  }

  const res = await fetch(`${API_BASE}${path}`, {
    method: options.method ?? "GET",
    headers,
    body: options.body !== undefined ? JSON.stringify(options.body) : undefined,
  });

  if (!res.ok) {
    let problem: ProblemDetails = { status: res.status, title: res.statusText };
    try {
      problem = (await res.json()) as ProblemDetails;
    } catch {
      // keep default problem details
    }
    throw new ApiClientError(res.status, problem);
  }

  if (res.status === 204) {
    return { data: undefined as T, headers: res.headers };
  }
  const data = (await res.json()) as T;
  return { data, headers: res.headers };
}

export async function devSignIn(email: string, displayName: string): Promise<DevSessionResp> {
  const { data } = await request<DevSessionResp>("/v1/dev/session", {
    method: "POST",
    body: { email, display_name: displayName },
  });
  return data;
}

export async function listGroups(token: string): Promise<GroupSummary[]> {
  const { data } = await request<GroupSummary[]>("/v1/groups", { token });
  return data;
}

export async function createGroup(
  token: string,
  name: string,
  defaultCcy: string,
): Promise<{ group_id: string }> {
  const { data } = await request<{ group_id: string }>("/v1/groups", {
    method: "POST",
    token,
    idempotencyKey: newIdempotencyKey(),
    body: { name, default_ccy: defaultCcy, simplify_debts: true },
  });
  return data;
}

export async function addGroupMember(
  token: string,
  groupId: string,
  email: string,
  displayName: string,
): Promise<{ user_id: string }> {
  const { data } = await request<{ user_id: string }>(`/v1/groups/${groupId}/members`, {
    method: "POST",
    token,
    idempotencyKey: newIdempotencyKey(),
    body: { email, display_name: displayName, role: "MEMBER" },
  });
  return data;
}

export async function getGroupBalances(
  token: string,
  groupId: string,
): Promise<{ balances: GroupBalancesResp; cacheStatus: string }> {
  const { data, headers } = await request<GroupBalancesResp>(
    `/v1/groups/${groupId}/balances`,
    { token },
  );
  return { balances: data, cacheStatus: headers.get("x-cache") ?? "DB" };
}

export async function listGroupExpenses(
  token: string,
  groupId: string,
): Promise<ExpenseListItem[]> {
  const { data } = await request<ExpenseListItem[]>(`/v1/groups/${groupId}/expenses`, {
    token,
  });
  return data;
}

export interface ExpensePayload {
  group_id: string;
  description: string;
  total_minor: number;
  currency_code: string;
  minor_exponent: number;
  split_type: "EQUAL" | "SHARES" | "EXACT";
  payers: { user_id: string; paid_minor: number }[];
  participants: { user_id: string; weight?: number; share_minor?: number }[];
}

export async function createExpense(token: string, payload: ExpensePayload): Promise<void> {
  await request("/v1/expenses", {
    method: "POST",
    token,
    idempotencyKey: newIdempotencyKey(),
    body: payload,
  });
}

export async function updateExpense(
  token: string,
  expenseId: string,
  version: number,
  payload: ExpensePayload,
): Promise<void> {
  await request(`/v1/expenses/${expenseId}`, {
    method: "PUT",
    token,
    idempotencyKey: newIdempotencyKey(),
    ifMatch: `"${version}"`,
    body: payload,
  });
}

export async function deleteExpense(
  token: string,
  expenseId: string,
  version: number,
): Promise<void> {
  await request(`/v1/expenses/${expenseId}`, {
    method: "DELETE",
    token,
    idempotencyKey: newIdempotencyKey(),
    ifMatch: `"${version}"`,
  });
}

export async function createSettlement(
  token: string,
  payload: {
    group_id: string;
    from_user_id: string;
    to_user_id: string;
    amount_minor: number;
    currency_code: string;
    minor_exponent: number;
  },
): Promise<void> {
  await request("/v1/settlements", {
    method: "POST",
    token,
    idempotencyKey: newIdempotencyKey(),
    body: payload,
  });
}
