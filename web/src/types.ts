export interface DevUser {
  user_id: string;
  email: string;
  display_name: string;
}

export interface DevSessionResp {
  token: string;
  user: DevUser;
}

export interface GroupMemberSummary {
  user_id: string;
  display_name: string;
  email: string | null;
  is_ghost: boolean;
  role: string;
}

export interface GroupSummary {
  group_id: string;
  name: string;
  default_ccy: string;
  simplify_debts: boolean;
  ledger_version: number;
  members: GroupMemberSummary[];
}

export interface UserBalance {
  user_id: string;
  net_minor: number;
}

export interface SimplifiedTransfer {
  from_user_id: string;
  to_user_id: string;
  amount_minor: number;
}

export interface CurrencyBalances {
  currency_code: string;
  net_balances: UserBalance[];
  simplified_transfers: SimplifiedTransfer[];
  algorithm_used: string;
}

export interface GroupBalancesResp {
  group_id: string;
  ledger_version: number;
  currencies: CurrencyBalances[];
}

export interface ExpensePosting {
  user_id: string;
  net_minor: number;
}

export interface ExpenseListItem {
  expense_id: string;
  group_id: string | null;
  description: string;
  total_minor: number;
  currency_code: string;
  minor_exponent: number;
  split_type: string;
  version: number;
  created_by: string;
  incurred_at: string;
  postings: ExpensePosting[];
}

export interface ProblemDetails {
  type?: string;
  title?: string;
  status?: number;
  code?: string;
  detail?: string;
  expected_version?: number;
  current_version?: number;
  trace_id?: string;
}

export class ApiClientError extends Error {
  status: number;
  problem: ProblemDetails;

  constructor(status: number, problem: ProblemDetails) {
    super(problem.detail ?? problem.title ?? problem.code ?? `HTTP ${status}`);
    this.status = status;
    this.problem = problem;
  }
}
