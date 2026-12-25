import { type FormEvent, useCallback, useEffect, useMemo, useState } from "react";
import { preview_hamilton_split, preview_simplify_debts } from "ledger-wasm";
import {
  addGroupMember,
  createExpense,
  createGroup,
  createSettlement,
  deleteExpense,
  devSignIn,
  getGroupBalances,
  listGroupExpenses,
  listGroups,
  updateExpense,
  type ExpensePayload,
} from "./api";
import { currencyExponent, formatMinor, formatSignedMinor, parseMajorToMinor } from "./money";
import type {
  DevUser,
  ExpenseListItem,
  GroupBalancesResp,
  GroupMemberSummary,
  GroupSummary,
} from "./types";

const SESSION_TOKEN_KEY = "hisaab_dev_token";
const SESSION_USER_KEY = "hisaab_dev_user";

interface WasmShare {
  user_id: string;
  share_minor: number;
}

interface WasmSimplifyResult {
  algorithm_used: string;
  transfers: { from_user_id: string; to_user_id: string; amount_minor: number }[];
}

export default function App() {
  const [token, setToken] = useState<string | null>(() => localStorage.getItem(SESSION_TOKEN_KEY));
  const [user, setUser] = useState<DevUser | null>(() => {
    const raw = localStorage.getItem(SESSION_USER_KEY);
    return raw ? (JSON.parse(raw) as DevUser) : null;
  });

  // Dev sign-in form
  const [loginEmail, setLoginEmail] = useState("alice@hisaab.dev");
  const [loginName, setLoginName] = useState("Alice");
  const [authBusy, setAuthBusy] = useState(false);

  // Groups & active selection
  const [groups, setGroups] = useState<GroupSummary[]>([]);
  const [selectedGroupId, setSelectedGroupId] = useState<string | null>(null);
  const [balances, setBalances] = useState<GroupBalancesResp | null>(null);
  const [cacheStatus, setCacheStatus] = useState("—");
  const [expenses, setExpenses] = useState<ExpenseListItem[]>([]);

  // Feedback banners
  const [errorMsg, setErrorMsg] = useState<string | null>(null);
  const [infoMsg, setInfoMsg] = useState<string | null>(null);

  // Create group form
  const [newGroupName, setNewGroupName] = useState("");
  const [newGroupCcy, setNewGroupCcy] = useState("USD");

  // Add member form
  const [memberEmail, setMemberEmail] = useState("");
  const [memberName, setMemberName] = useState("");

  // Simplified debts mode toggle
  const [debtViewMode, setDebtViewMode] = useState<"server" | "wasm">("server");

  // Add Expense form
  const [expDesc, setExpDesc] = useState("");
  const [expTotal, setExpTotal] = useState("100.00");
  const [expCcy, setExpCcy] = useState("USD");
  const [expSplitType, setExpSplitType] = useState<"EQUAL" | "SHARES" | "EXACT">("EQUAL");
  const [payerAmounts, setPayerAmounts] = useState<Record<string, string>>({});
  const [participantIncluded, setParticipantIncluded] = useState<Record<string, boolean>>({});
  const [participantWeights, setParticipantWeights] = useState<Record<string, string>>({});
  const [participantExact, setParticipantExact] = useState<Record<string, string>>({});

  // Edit Expense OCC modal
  const [editing, setEditing] = useState<ExpenseListItem | null>(null);
  const [editDesc, setEditDesc] = useState("");
  const [editTotal, setEditTotal] = useState("");
  const [editVersionOverride, setEditVersionOverride] = useState("");

  // Settle Up form
  const [settleFrom, setSettleFrom] = useState("");
  const [settleTo, setSettleTo] = useState("");
  const [settleAmount, setSettleAmount] = useState("");

  const activeGroup = useMemo(
    () => groups.find((g) => g.group_id === selectedGroupId) ?? null,
    [groups, selectedGroupId],
  );

  const memberNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const m of activeGroup?.members ?? []) {
      map.set(m.user_id, m.display_name);
    }
    return map;
  }, [activeGroup]);

  const refreshGroups = useCallback(
    async (authToken: string, preferredGroupId?: string) => {
      const list = await listGroups(authToken);
      setGroups(list);
      setSelectedGroupId((prev) => {
        if (preferredGroupId && list.some((g) => g.group_id === preferredGroupId)) {
          return preferredGroupId;
        }
        if (prev && list.some((g) => g.group_id === prev)) {
          return prev;
        }
        return list[0]?.group_id ?? null;
      });
    },
    [],
  );

  const refreshGroupDetails = useCallback(async (authToken: string, groupId: string) => {
    const [balRes, expRes] = await Promise.all([
      getGroupBalances(authToken, groupId),
      listGroupExpenses(authToken, groupId),
    ]);
    setBalances(balRes.balances);
    setCacheStatus(balRes.cacheStatus);
    setExpenses(expRes);
  }, []);

  useEffect(() => {
    if (!token) return;
    void refreshGroups(token).catch((err: unknown) => {
      setErrorMsg(err instanceof Error ? err.message : "Failed to load groups");
    });
  }, [token, refreshGroups]);

  useEffect(() => {
    if (!token || !selectedGroupId) {
      setBalances(null);
      setExpenses([]);
      return;
    }
    void refreshGroupDetails(token, selectedGroupId).catch((err: unknown) => {
      setErrorMsg(err instanceof Error ? err.message : "Failed to load group details");
    });
  }, [token, selectedGroupId, refreshGroupDetails]);

  // Seed default payer/participant selections whenever active group membership changes.
  useEffect(() => {
    if (!activeGroup) return;
    setExpCcy(activeGroup.default_ccy);
    setParticipantIncluded((prev) => {
      const next: Record<string, boolean> = {};
      for (const m of activeGroup.members) {
        next[m.user_id] = prev[m.user_id] ?? true;
      }
      return next;
    });
    setParticipantWeights((prev) => {
      const next: Record<string, string> = {};
      for (const m of activeGroup.members) {
        next[m.user_id] = prev[m.user_id] ?? "1";
      }
      return next;
    });
    setPayerAmounts((prev) => {
      const next: Record<string, string> = {};
      for (const m of activeGroup.members) {
        next[m.user_id] = prev[m.user_id] ?? "";
      }
      return next;
    });
    if (!settleFrom && activeGroup.members[0]) {
      setSettleFrom(activeGroup.members[0].user_id);
    }
    if (!settleTo && activeGroup.members[1]) {
      setSettleTo(activeGroup.members[1].user_id);
    }
  }, [activeGroup, settleFrom, settleTo]);

  // Live Rust WASM Hamilton split preview (zero floating-point math!).
  const wasmSplitPreview = useMemo<{
    shares: WasmShare[];
    error: string | null;
  }>(() => {
    if (!activeGroup) return { shares: [], error: null };
    const exp = currencyExponent(expCcy);
    const totalMinor = parseMajorToMinor(expTotal, exp);
    if (totalMinor === null || totalMinor <= 0) {
      return { shares: [], error: "Enter a positive total amount" };
    }
    const activeMembers = activeGroup.members.filter((m) => participantIncluded[m.user_id]);
    if (activeMembers.length === 0) {
      return { shares: [], error: "Select at least one participant" };
    }
    if (expSplitType === "EXACT") {
      const shares: WasmShare[] = [];
      let sum = 0;
      for (const m of activeMembers) {
        const s = parseMajorToMinor(participantExact[m.user_id] ?? "0", exp);
        if (s === null || s < 0) {
          return { shares: [], error: `Invalid exact share for ${m.display_name}` };
        }
        sum += s;
        shares.push({ user_id: m.user_id, share_minor: s });
      }
      if (sum !== totalMinor) {
        return {
          shares,
          error: `Exact shares sum to ${formatMinor(sum, expCcy, exp)} (expected ${formatMinor(totalMinor, expCcy, exp)})`,
        };
      }
      return { shares, error: null };
    }

    try {
      const weightsPayload = activeMembers.map((m) => ({
        user_id: m.user_id,
        weight:
          expSplitType === "EQUAL"
            ? 1
            : Math.max(0, Number.parseInt(participantWeights[m.user_id] ?? "1", 10) || 0),
      }));
      const rawJson = preview_hamilton_split(BigInt(totalMinor), JSON.stringify(weightsPayload));
      const parsed = JSON.parse(rawJson) as WasmShare[];
      return { shares: parsed, error: null };
    } catch (err) {
      return { shares: [], error: String(err) };
    }
  }, [activeGroup, expCcy, expTotal, expSplitType, participantIncluded, participantWeights, participantExact]);

  // Live Rust WASM debt simplification preview from current balances.
  const wasmSimplifiedPreview = useMemo<WasmSimplifyResult | null>(() => {
    const first = balances?.currencies[0];
    if (!first || first.net_balances.length === 0) return null;
    try {
      const raw = preview_simplify_debts(JSON.stringify(first.net_balances));
      return JSON.parse(raw) as WasmSimplifyResult;
    } catch {
      return null;
    }
  }, [balances]);

  async function handleSignIn(e: FormEvent) {
    e.preventDefault();
    setErrorMsg(null);
    setAuthBusy(true);
    try {
      const session = await devSignIn(loginEmail, loginName);
      localStorage.setItem(SESSION_TOKEN_KEY, session.token);
      localStorage.setItem(SESSION_USER_KEY, JSON.stringify(session.user));
      setToken(session.token);
      setUser(session.user);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Dev sign-in failed");
    } finally {
      setAuthBusy(false);
    }
  }

  function handleSignOut() {
    localStorage.removeItem(SESSION_TOKEN_KEY);
    localStorage.removeItem(SESSION_USER_KEY);
    setToken(null);
    setUser(null);
    setGroups([]);
    setSelectedGroupId(null);
    setBalances(null);
    setExpenses([]);
  }

  async function handleCreateGroup(e: FormEvent) {
    e.preventDefault();
    if (!token || !newGroupName.trim()) return;
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      const created = await createGroup(token, newGroupName.trim(), newGroupCcy);
      setNewGroupName("");
      await refreshGroups(token, created.group_id);
      setInfoMsg(`Created group "${newGroupName.trim()}".`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to create group");
    }
  }

  async function handleAddMember(e: FormEvent) {
    e.preventDefault();
    if (!token || !activeGroup || !memberEmail.trim() || !memberName.trim()) return;
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      await addGroupMember(token, activeGroup.group_id, memberEmail.trim(), memberName.trim());
      const addedName = memberName.trim();
      setMemberEmail("");
      setMemberName("");
      await refreshGroups(token, activeGroup.group_id);
      await refreshGroupDetails(token, activeGroup.group_id);
      setInfoMsg(`Added ${addedName} to ${activeGroup.name}.`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to add member");
    }
  }

  async function handleCreateExpense(e: FormEvent) {
    e.preventDefault();
    if (!token || !activeGroup) return;
    setErrorMsg(null);
    setInfoMsg(null);

    const exp = currencyExponent(expCcy);
    const totalMinor = parseMajorToMinor(expTotal, exp);
    if (totalMinor === null || totalMinor <= 0) {
      setErrorMsg("Enter a valid positive total amount.");
      return;
    }

    const payers: { user_id: string; paid_minor: number }[] = [];
    for (const m of activeGroup.members) {
      const raw = (payerAmounts[m.user_id] ?? "").trim();
      if (!raw || raw === "0" || raw === "0.00") continue;
      const minor = parseMajorToMinor(raw, exp);
      if (minor === null || minor < 0) {
        setErrorMsg(`Invalid paid amount for ${m.display_name}.`);
        return;
      }
      if (minor > 0) {
        payers.push({ user_id: m.user_id, paid_minor: minor });
      }
    }

    // Convenience: if no payer amounts were entered, default to current user paying total.
    if (payers.length === 0 && user) {
      payers.push({ user_id: user.user_id, paid_minor: totalMinor });
    }

    const payerSum = payers.reduce((acc, p) => acc + p.paid_minor, 0);
    if (payerSum !== totalMinor) {
      setErrorMsg(
        `Payer amounts sum to ${formatMinor(payerSum, expCcy, exp)}, expected ${formatMinor(totalMinor, expCcy, exp)}.`,
      );
      return;
    }

    const activeMembers = activeGroup.members.filter((m) => participantIncluded[m.user_id]);
    if (activeMembers.length === 0) {
      setErrorMsg("Select at least one participant.");
      return;
    }

    const participants =
      expSplitType === "EXACT"
        ? activeMembers.map((m) => ({
            user_id: m.user_id,
            share_minor: parseMajorToMinor(participantExact[m.user_id] ?? "0", exp) ?? 0,
          }))
        : activeMembers.map((m) => ({
            user_id: m.user_id,
            weight:
              expSplitType === "EQUAL"
                ? 1
                : Math.max(0, Number.parseInt(participantWeights[m.user_id] ?? "1", 10) || 0),
          }));

    const payload: ExpensePayload = {
      group_id: activeGroup.group_id,
      description: expDesc.trim(),
      total_minor: totalMinor,
      currency_code: expCcy,
      minor_exponent: exp,
      split_type: expSplitType,
      payers,
      participants,
    };

    try {
      await createExpense(token, payload);
      setExpDesc("");
      setPayerAmounts({});
      await refreshGroups(token, activeGroup.group_id);
      await refreshGroupDetails(token, activeGroup.group_id);
      setInfoMsg(`Recorded expense "${payload.description}".`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to create expense");
    }
  }

  function openEditModal(expense: ExpenseListItem) {
    setEditing(expense);
    setEditDesc(expense.description);
    const exp = expense.minor_exponent;
    const divisor = 10 ** exp;
    const whole = Math.floor(expense.total_minor / divisor);
    const frac = String(expense.total_minor % divisor).padStart(exp, "0");
    setEditTotal(exp === 0 ? String(whole) : `${whole}.${frac}`);
    setEditVersionOverride(String(expense.version));
    setErrorMsg(null);
  }

  async function handleSaveEdit(e: FormEvent) {
    e.preventDefault();
    if (!token || !activeGroup || !editing) return;
    setErrorMsg(null);
    setInfoMsg(null);
    const totalMinor = parseMajorToMinor(editTotal, editing.minor_exponent);
    if (totalMinor === null || totalMinor <= 0) {
      setErrorMsg("Enter a valid positive total amount.");
      return;
    }
    const ver = Number.parseInt(editVersionOverride, 10);
    if (!Number.isInteger(ver) || ver < 1) {
      setErrorMsg("Version must be >= 1.");
      return;
    }
    const payerId = user?.user_id ?? editing.created_by;
    const payload: ExpensePayload = {
      group_id: activeGroup.group_id,
      description: editDesc.trim(),
      total_minor: totalMinor,
      currency_code: editing.currency_code,
      minor_exponent: editing.minor_exponent,
      split_type: "EQUAL",
      payers: [{ user_id: payerId, paid_minor: totalMinor }],
      participants: activeGroup.members.map((m) => ({ user_id: m.user_id, weight: 1 })),
    };
    try {
      await updateExpense(token, editing.expense_id, ver, payload);
      setEditing(null);
      await refreshGroups(token, activeGroup.group_id);
      await refreshGroupDetails(token, activeGroup.group_id);
      setInfoMsg(`Updated expense "${payload.description}" (OCC If-Match: "${ver}").`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to update expense");
    }
  }

  async function handleDeleteExpense(expense: ExpenseListItem) {
    if (!token || !activeGroup) return;
    setErrorMsg(null);
    setInfoMsg(null);
    try {
      await deleteExpense(token, expense.expense_id, expense.version);
      await refreshGroups(token, activeGroup.group_id);
      await refreshGroupDetails(token, activeGroup.group_id);
      setInfoMsg(`Reversed & deleted "${expense.description}".`);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to delete expense");
    }
  }

  async function handleSettle(e: FormEvent) {
    e.preventDefault();
    if (!token || !activeGroup) return;
    setErrorMsg(null);
    setInfoMsg(null);
    const exp = currencyExponent(activeGroup.default_ccy);
    const amountMinor = parseMajorToMinor(settleAmount, exp);
    if (amountMinor === null || amountMinor <= 0) {
      setErrorMsg("Enter a positive settlement amount.");
      return;
    }
    try {
      await createSettlement(token, {
        group_id: activeGroup.group_id,
        from_user_id: settleFrom,
        to_user_id: settleTo,
        amount_minor: amountMinor,
        currency_code: activeGroup.default_ccy,
        minor_exponent: exp,
      });
      setSettleAmount("");
      await refreshGroups(token, activeGroup.group_id);
      await refreshGroupDetails(token, activeGroup.group_id);
      setInfoMsg("Settlement recorded.");
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : "Failed to record settlement");
    }
  }

  if (!token || !user) {
    return (
      <div className="auth-shell">
        <form className="auth-card" onSubmit={(e) => void handleSignIn(e)}>
          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between" }}>
            <h1>Hisaab Ledger</h1>
            <span className="badge green">WASM Ready</span>
          </div>
          <p className="subtitle">
            Dev sign-in issues a real EdDSA JWT verified by Axum and PostgreSQL Row-Level Security.
          </p>
          {errorMsg && <div className="alert error" style={{ marginBottom: 12 }}>{errorMsg}</div>}
          <div className="field" style={{ marginBottom: 12 }}>
            <label htmlFor="login-email">Email</label>
            <input
              id="login-email"
              type="email"
              required
              value={loginEmail}
              onChange={(e) => setLoginEmail(e.target.value)}
            />
          </div>
          <div className="field" style={{ marginBottom: 18 }}>
            <label htmlFor="login-name">Display Name</label>
            <input
              id="login-name"
              type="text"
              required
              value={loginName}
              onChange={(e) => setLoginName(e.target.value)}
            />
          </div>
          <button type="submit" className="primary" style={{ width: "100%" }} disabled={authBusy}>
            {authBusy ? "Signing in…" : "Sign In (Dev JWT)"}
          </button>
        </form>
      </div>
    );
  }

  const primaryCurrency = balances?.currencies[0] ?? null;
  const shownTransfers =
    debtViewMode === "wasm" && wasmSimplifiedPreview
      ? wasmSimplifiedPreview.transfers
      : primaryCurrency?.simplified_transfers ?? [];
  const shownAlgorithm =
    debtViewMode === "wasm" && wasmSimplifiedPreview
      ? wasmSimplifiedPreview.algorithm_used
      : primaryCurrency?.algorithm_used ?? "EXACT_BITMASK_DP";

  return (
    <div className="app-shell">
      <aside className="sidebar">
        <div className="brand">
          <h1>Hisaab</h1>
          <span className="badge green">Zero-Float</span>
        </div>

        <form onSubmit={(e) => void handleCreateGroup(e)} className="card" style={{ padding: 12 }}>
          <h3 style={{ fontSize: "0.85rem" }}>Create Group</h3>
          <input
            aria-label="New group name"
            placeholder="Group name (e.g. Goa Trip)"
            value={newGroupName}
            onChange={(e) => setNewGroupName(e.target.value)}
            required
          />
          <div className="row">
            <select
              aria-label="Group currency"
              value={newGroupCcy}
              onChange={(e) => setNewGroupCcy(e.target.value)}
            >
              <option value="USD">USD</option>
              <option value="EUR">EUR</option>
              <option value="INR">INR</option>
              <option value="JPY">JPY</option>
              <option value="KWD">KWD</option>
            </select>
            <button type="submit" className="primary">
              Create
            </button>
          </div>
        </form>

        <div className="group-list">
          <div className="muted" style={{ fontSize: "0.75rem", textTransform: "uppercase" }}>
            Your Groups ({groups.length})
          </div>
          {groups.map((g) => (
            <button
              key={g.group_id}
              type="button"
              className={`group-item ${g.group_id === selectedGroupId ? "active" : ""}`}
              onClick={() => setSelectedGroupId(g.group_id)}
            >
              <strong>{g.name}</strong>
              <span>
                {g.members.length} members · {g.default_ccy} · v{g.ledger_version}
              </span>
            </button>
          ))}
        </div>

        <div className="footer-user">
          <div>
            <strong>{user.display_name}</strong>
            <div className="muted" style={{ fontSize: "0.78rem" }}>
              {user.email}
            </div>
          </div>
          <button type="button" onClick={handleSignOut}>
            Sign Out
          </button>
        </div>
      </aside>

      <main className="main">
        {errorMsg && (
          <div className="alert error" role="alert">
            {errorMsg}
          </div>
        )}
        {infoMsg && (
          <div className="alert success" role="status">
            {infoMsg}
          </div>
        )}

        {!activeGroup ? (
          <div className="card">
            <h3>Welcome, {user.display_name}</h3>
            <p className="empty">Create a group on the left to start tracking expenses.</p>
          </div>
        ) : (
          <>
            <header className="topbar">
              <div>
                <h2>{activeGroup.name}</h2>
                <div className="pills">
                  <span className="badge mono">ledger_version: {balances?.ledger_version ?? activeGroup.ledger_version}</span>
                  <span className="badge blue mono">X-Cache: {cacheStatus}</span>
                  <span className="badge green">{activeGroup.members.length} members</span>
                </div>
              </div>
              <button
                type="button"
                onClick={() => void refreshGroupDetails(token, activeGroup.group_id)}
              >
                Refresh
              </button>
            </header>

            {/* Members + Add Member */}
            <section className="card">
              <div className="card-header">
                <h3>Members</h3>
              </div>
              <div className="member-grid">
                {activeGroup.members.map((m: GroupMemberSummary) => (
                  <div key={m.user_id} className="member-chip">
                    <strong>{m.display_name}</strong>
                    {m.is_ghost && <span className="badge">Ghost</span>}
                  </div>
                ))}
              </div>
              <form className="row" onSubmit={(e) => void handleAddMember(e)}>
                <div className="field">
                  <label htmlFor="member-name">Display Name</label>
                  <input
                    id="member-name"
                    placeholder="e.g. Bob"
                    value={memberName}
                    onChange={(e) => setMemberName(e.target.value)}
                    required
                  />
                </div>
                <div className="field">
                  <label htmlFor="member-email">Email</label>
                  <input
                    id="member-email"
                    type="email"
                    placeholder="e.g. bob@hisaab.dev"
                    value={memberEmail}
                    onChange={(e) => setMemberEmail(e.target.value)}
                    required
                  />
                </div>
                <button type="submit" className="primary" style={{ flex: "0 0 auto" }}>
                  Add Member
                </button>
              </form>
            </section>

            <div className="grid-2">
              {/* Balances & Simplified Debts */}
              <section className="card" data-testid="simplified-debts-card">
                <div className="card-header">
                  <h3>Balances & Simplified Debts</h3>
                  <div className="tabs">
                    <button
                      type="button"
                      className={debtViewMode === "server" ? "active" : ""}
                      onClick={() => setDebtViewMode("server")}
                    >
                      Server
                    </button>
                    <button
                      type="button"
                      className={debtViewMode === "wasm" ? "active" : ""}
                      onClick={() => setDebtViewMode("wasm")}
                    >
                      WASM Preview
                    </button>
                  </div>
                </div>

                {!primaryCurrency || primaryCurrency.net_balances.length === 0 ? (
                  <p className="empty">All settled up — zero outstanding balances.</p>
                ) : (
                  <>
                    <div className="muted" style={{ fontSize: "0.78rem" }}>
                      Net Balances ({primaryCurrency.currency_code})
                    </div>
                    <div className="list" data-testid="net-balances-list">
                      {primaryCurrency.net_balances.map((b) => (
                        <div key={b.user_id} className="list-row">
                          <span>{memberNameById.get(b.user_id) ?? b.user_id}</span>
                          <span
                            className={`mono ${b.net_minor >= 0 ? "positive" : "negative"}`}
                            style={{ fontWeight: 600 }}
                          >
                            {formatSignedMinor(b.net_minor, primaryCurrency.currency_code)}
                          </span>
                        </div>
                      ))}
                    </div>

                    <div className="card-header" style={{ marginTop: 6 }}>
                      <span className="muted" style={{ fontSize: "0.78rem" }}>
                        Simplified Transfers
                      </span>
                      <span className="badge green mono" data-testid="transfer-summary-badge">
                        {shownTransfers.length} transfers · {shownAlgorithm}
                      </span>
                    </div>
                    <div className="list" data-testid="simplified-transfers-list">
                      {shownTransfers.map((t) => (
                        <div
                          key={`${t.from_user_id}-${t.to_user_id}`}
                          className="list-row"
                          data-testid="simplified-transfer-row"
                        >
                          <span>
                            <strong>{memberNameById.get(t.from_user_id) ?? t.from_user_id}</strong>{" "}
                            → <strong>{memberNameById.get(t.to_user_id) ?? t.to_user_id}</strong>
                          </span>
                          <span className="mono positive" style={{ fontWeight: 600 }}>
                            {formatMinor(t.amount_minor, primaryCurrency.currency_code)}
                          </span>
                        </div>
                      ))}
                    </div>
                  </>
                )}
              </section>

              {/* Settle Up */}
              <section className="card">
                <h3>Settle Up</h3>
                <p className="muted" style={{ margin: 0 }}>
                  Records an append-only zero-sum <code>SETTLEMENT</code> ledger transaction.
                </p>
                <form
                  onSubmit={(e) => void handleSettle(e)}
                  style={{ display: "flex", flexDirection: "column", gap: 10 }}
                >
                  <div className="field">
                    <label htmlFor="settle-from">From (Debtor paying)</label>
                    <select
                      id="settle-from"
                      value={settleFrom}
                      onChange={(e) => setSettleFrom(e.target.value)}
                    >
                      {activeGroup.members.map((m) => (
                        <option key={m.user_id} value={m.user_id}>
                          {m.display_name}
                        </option>
                      ))}
                    </select>
                  </div>
                  <div className="field">
                    <label htmlFor="settle-to">To (Creditor receiving)</label>
                    <select
                      id="settle-to"
                      value={settleTo}
                      onChange={(e) => setSettleTo(e.target.value)}
                    >
                      {activeGroup.members.map((m) => (
                        <option key={m.user_id} value={m.user_id}>
                          {m.display_name}
                        </option>
                      ))}
                    </select>
                  </div>
                  <div className="field">
                    <label htmlFor="settle-amount">Amount ({activeGroup.default_ccy})</label>
                    <input
                      id="settle-amount"
                      placeholder="e.g. 50.00"
                      value={settleAmount}
                      onChange={(e) => setSettleAmount(e.target.value)}
                      required
                    />
                  </div>
                  <button type="submit" className="primary">
                    Record Settlement
                  </button>
                </form>
              </section>
            </div>

            {/* Add Multi-Payer Expense with Live WASM Hamilton Preview */}
            <section className="card">
              <div className="card-header">
                <h3>Add Multi-Payer Expense</h3>
                <span className="badge green">Live Rust WASM Preview</span>
              </div>
              <form
                onSubmit={(e) => void handleCreateExpense(e)}
                style={{ display: "flex", flexDirection: "column", gap: 12 }}
              >
                <div className="row">
                  <div className="field" style={{ flex: 2 }}>
                    <label htmlFor="exp-desc">Description</label>
                    <input
                      id="exp-desc"
                      placeholder="e.g. Tokyo Ramen Dinner"
                      value={expDesc}
                      onChange={(e) => setExpDesc(e.target.value)}
                      required
                    />
                  </div>
                  <div className="field">
                    <label htmlFor="exp-total">Total</label>
                    <input
                      id="exp-total"
                      className="mono"
                      value={expTotal}
                      onChange={(e) => setExpTotal(e.target.value)}
                      required
                    />
                  </div>
                  <div className="field" style={{ flex: 0.7 }}>
                    <label htmlFor="exp-ccy">Currency</label>
                    <select
                      id="exp-ccy"
                      value={expCcy}
                      onChange={(e) => setExpCcy(e.target.value)}
                    >
                      <option value="USD">USD</option>
                      <option value="EUR">EUR</option>
                      <option value="INR">INR</option>
                      <option value="JPY">JPY</option>
                      <option value="KWD">KWD</option>
                    </select>
                  </div>
                  <div className="field" style={{ flex: 0.9 }}>
                    <label htmlFor="exp-split">Split Type</label>
                    <select
                      id="exp-split"
                      value={expSplitType}
                      onChange={(e) =>
                        setExpSplitType(e.target.value as "EQUAL" | "SHARES" | "EXACT")
                      }
                    >
                      <option value="EQUAL">EQUAL</option>
                      <option value="SHARES">SHARES</option>
                      <option value="EXACT">EXACT</option>
                    </select>
                  </div>
                </div>

                <div className="split-editor-row muted">
                  <span>Member (check to include in split)</span>
                  <span>Paid ({expCcy})</span>
                  <span>
                    {expSplitType === "EXACT"
                      ? `Share (${expCcy})`
                      : expSplitType === "SHARES"
                        ? "Weight"
                        : "Split"}
                  </span>
                </div>
                <div className="list">
                  {activeGroup.members.map((m) => (
                    <div key={m.user_id} className="split-editor-row">
                      <label style={{ display: "flex", alignItems: "center", gap: 8 }}>
                        <input
                          type="checkbox"
                          style={{ width: "auto" }}
                          checked={Boolean(participantIncluded[m.user_id])}
                          onChange={(e) =>
                            setParticipantIncluded((prev) => ({
                              ...prev,
                              [m.user_id]: e.target.checked,
                            }))
                          }
                        />
                        <span>{m.display_name}</span>
                      </label>
                      <input
                        aria-label={`Paid by ${m.display_name}`}
                        className="mono"
                        placeholder="0.00"
                        value={payerAmounts[m.user_id] ?? ""}
                        onChange={(e) =>
                          setPayerAmounts((prev) => ({ ...prev, [m.user_id]: e.target.value }))
                        }
                      />
                      {expSplitType === "EXACT" ? (
                        <input
                          aria-label={`Exact share for ${m.display_name}`}
                          className="mono"
                          placeholder="0.00"
                          value={participantExact[m.user_id] ?? ""}
                          onChange={(e) =>
                            setParticipantExact((prev) => ({
                              ...prev,
                              [m.user_id]: e.target.value,
                            }))
                          }
                        />
                      ) : expSplitType === "SHARES" ? (
                        <input
                          aria-label={`Weight for ${m.display_name}`}
                          className="mono"
                          value={participantWeights[m.user_id] ?? "1"}
                          onChange={(e) =>
                            setParticipantWeights((prev) => ({
                              ...prev,
                              [m.user_id]: e.target.value,
                            }))
                          }
                        />
                      ) : (
                        <span className="muted">Equal (1×)</span>
                      )}
                    </div>
                  ))}
                </div>

                <div className="preview-box" data-testid="wasm-split-preview">
                  <div className="card-header">
                    <span className="muted" style={{ fontSize: "0.78rem" }}>
                      Hamilton Split Preview (computed locally in Rust WASM)
                    </span>
                    <span className="badge green">Exact Minor Units</span>
                  </div>
                  {wasmSplitPreview.error ? (
                    <span className="negative" style={{ fontSize: "0.84rem" }}>
                      {wasmSplitPreview.error}
                    </span>
                  ) : (
                    <div className="pills">
                      {wasmSplitPreview.shares.map((s) => (
                        <span key={s.user_id} className="badge mono">
                          {memberNameById.get(s.user_id) ?? s.user_id}:{" "}
                          {formatMinor(s.share_minor, expCcy)}
                        </span>
                      ))}
                    </div>
                  )}
                </div>

                <button type="submit" className="primary" style={{ alignSelf: "flex-start" }}>
                  Save Expense
                </button>
              </form>
            </section>

            {/* Expense History */}
            <section className="card">
              <h3>Expenses ({expenses.length})</h3>
              {expenses.length === 0 ? (
                <p className="empty">No expenses recorded yet.</p>
              ) : (
                <div className="list">
                  {expenses.map((exp) => (
                    <div key={exp.expense_id} className="list-row">
                      <div>
                        <strong>{exp.description}</strong>
                        <div className="muted mono" style={{ fontSize: "0.76rem" }}>
                          {exp.split_type} · v{exp.version} ·{" "}
                          {formatMinor(exp.total_minor, exp.currency_code, exp.minor_exponent)}
                        </div>
                      </div>
                      <div style={{ display: "flex", gap: 8 }}>
                        <button type="button" onClick={() => openEditModal(exp)}>
                          Edit (OCC)
                        </button>
                        <button
                          type="button"
                          className="danger"
                          onClick={() => void handleDeleteExpense(exp)}
                        >
                          Delete
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </section>
          </>
        )}
      </main>

      {editing && (
        <div className="modal-backdrop" role="dialog" aria-modal="true">
          <form className="modal" onSubmit={(e) => void handleSaveEdit(e)}>
            <h3>Edit Expense (OCC If-Match)</h3>
            <div className="field">
              <label htmlFor="edit-desc">Description</label>
              <input
                id="edit-desc"
                value={editDesc}
                onChange={(e) => setEditDesc(e.target.value)}
                required
              />
            </div>
            <div className="row">
              <div className="field">
                <label htmlFor="edit-total">Total ({editing.currency_code})</label>
                <input
                  id="edit-total"
                  className="mono"
                  value={editTotal}
                  onChange={(e) => setEditTotal(e.target.value)}
                  required
                />
              </div>
              <div className="field">
                <label htmlFor="edit-version">If-Match Version</label>
                <input
                  id="edit-version"
                  className="mono"
                  value={editVersionOverride}
                  onChange={(e) => setEditVersionOverride(e.target.value)}
                  required
                />
              </div>
            </div>
            <div style={{ display: "flex", justifyContent: "flex-end", gap: 8 }}>
              <button type="button" className="ghost" onClick={() => setEditing(null)}>
                Cancel
              </button>
              <button type="submit" className="primary">
                Save Revision
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
