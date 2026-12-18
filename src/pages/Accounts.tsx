

import {
  ArrowDown,
  ArrowUp,
  ArrowUpDown,
  BookCopy,
  Download,
  LayoutGrid,
  List,
  Search,
  Sparkles,
  ToggleLeft,
  ToggleRight,
  Trash2,
  Upload,
} from "lucide-react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import AccountDetailsDialog from "../components/accounts/AccountDetailsDialog";
import AccountGrid from "../components/accounts/AccountGrid";
import CodexAccountsPanel from "../components/accounts/CodexAccountsPanel";
import FreepiAccountsPanel from "../components/accounts/FreepiAccountsPanel";
import QwenAccountsPanel from "../components/accounts/QwenAccountsPanel";
import WorkbuddyAccountsPanel from "../components/accounts/WorkbuddyAccountsPanel";
import ZcodeAccountsPanel from "../components/accounts/ZcodeAccountsPanel";
import AccountTable from "../components/accounts/AccountTable";
import AddAccountDialog from "../components/accounts/AddAccountDialog";
import RefreshMenuControl from "../components/accounts/RefreshMenuControl";
import DeviceFingerprintDialog from "../components/accounts/DeviceFingerprintDialog";
import ModalDialog from "../components/common/ModalDialog";
import Pagination from "../components/common/Pagination";
import AccountErrorDialog from "../components/accounts/AccountErrorDialog";
import { showToast } from "../components/common/ToastContainer";
import { exportAccounts } from "../services/accountService";
import { copyToClipboard } from "../utils/clipboard";
import { useAccountStore } from "../stores/useAccountStore";
import { useCodexAccountStore } from "../stores/useCodexAccountStore";
import { useFreepiAccountStore } from "../stores/useFreepiAccountStore";
import { useQwenAccountStore } from "../stores/useQwenAccountStore";
import { useWorkbuddyAccountStore } from "../stores/useWorkbuddyAccountStore";
import { useConfigStore } from "../stores/useConfigStore";
import { Account, getAccountTier, ImportAccountEntry } from "../types/account";
import { parseTags } from "../utils/tagUtils";
import {
  hasAnyDedicatedArgonQuota,
  isValidQuotaSortMetric,
  nextSortStateOnMetricChange,
  nextSortStateOnToggle,
  sortAccounts,
  type AccountSortState,
  type QuotaSortMetric,
} from "../utils/accountSort";
import { isAccountAbnormal } from "../utils/accountStatus";
import { cn } from "../utils/cn";
import { isTauri } from "../utils/env";
import { request as invoke } from "../utils/request";
import { useTranslation } from "react-i18next";
import { motion } from "framer-motion";
import { useLocation } from "react-router-dom";

type FilterType = "all" | "pro" | "plus" | "ultra" | "enterprise" | "free" | "abnormal";
type ViewMode = "list" | "grid";


function Accounts() {
  const [importingCodex, setImportingCodex] = useState(false);
  const closeImportCodex = useCallback(() => setImportingCodex(false), []);
  const [importingWorkbuddy, setImportingWorkbuddy] = useState(false);
  const closeImportWorkbuddy = useCallback(() => setImportingWorkbuddy(false), []);
  const [importingFreepi, setImportingFreepi] = useState(false);
  const closeImportFreepi = useCallback(() => setImportingFreepi(false), []);
  const [importingQwen, setImportingQwen] = useState(false);
  const closeImportQwen = useCallback(() => setImportingQwen(false), []);
  const [importingZcode, setImportingZcode] = useState(false);
  const closeImportZcode = useCallback(() => setImportingZcode(false), []);
  const { t } = useTranslation();
  const {
    accounts,
    currentAccount,
    activeClients,
    fetchAccounts,
    fetchCurrentAccount,
    fetchActiveClients,
    addAccount,
    batchImportAccounts,
    deleteAccount,
    deleteAccounts,
    switchAccount,
    loading,
    refreshQuota,
    toggleProxyStatus,
    reorderAccounts,
    warmUpAccounts,
    warmUpAccount,
    updateAccountLabel,
    updateAccountPriority,
    updateAccountModelAccess,
    updateAccountProjectId,
    autoFetchAccountProjectId,
  } = useAccountStore();
  const { config } = useConfigStore();

  const [searchQuery, setSearchQuery] = useState('');
  const [filter, setFilter] = useState<FilterType>('all');
  const [importProgress, setImportProgress] = useState<{
    current: number;
    total: number;
    success: number;
    failed: number;
    current_email?: string;
  } | null>(null);

  // [NEW #3726] 监听后端批量导入流式进度事件
  useEffect(() => {
    if (!isTauri()) return;
    let disposed = false;
    const unlistenPromise = import('@tauri-apps/api/event').then(({ listen }) =>
      listen<{ current: number; total: number; success: number; failed: number; current_email?: string }>(
        'accounts://import-progress',
        (event) => {
          if (disposed) return;
          setImportProgress(event.payload);
        }
      )
    );
    return () => {
      disposed = true;
      void unlistenPromise.then((fn) => fn()).catch(() => {});
    };
  }, []);
  const [isSearchExpanded, setIsSearchExpanded] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const [viewMode, setViewMode] = useState<ViewMode>(() => {
    const saved = localStorage.getItem('accounts_view_mode');
    return (saved === 'list' || saved === 'grid') ? saved : 'list';
  });

  // Save view mode preference
  useEffect(() => {
    localStorage.setItem('accounts_view_mode', viewMode);
  }, [viewMode]);

  const [sortState, setSortState] = useState<AccountSortState>(() => {
    const savedMetric = localStorage.getItem('accounts_quota_sort_metric');
    return {
      key: null,
      direction: null,
      quotaMetric: isValidQuotaSortMetric(savedMetric) ? savedMetric : 'gemini_5h',
    };
  });

  useEffect(() => {
    localStorage.setItem('accounts_quota_sort_metric', sortState.quotaMetric);
  }, [sortState.quotaMetric]);

  const handleSortToggle = (key: 'quota' | 'last_used') => {
    setSortState((prev) => nextSortStateOnToggle(prev, key));
    setCurrentPage(1);
  };

  const handleQuotaMetricChange = (metric: QuotaSortMetric) => {
    setSortState((prev) => nextSortStateOnMetricChange(prev, metric));
    setCurrentPage(1);
  };

  const location = useLocation();
  useEffect(() => {
    if (location.state && (location.state as any).filter) {
      const targetFilter = (location.state as any).filter as FilterType;
      if (['all', 'pro', 'plus', 'ultra', 'enterprise', 'free', 'abnormal'].includes(targetFilter)) {
        setFilter(targetFilter);
      }
    }
  }, [location.state]);
  const [selectedIds, setSelectedIds] = useState<Set<string>>(new Set());
  const [deviceAccount, setDeviceAccount] = useState<Account | null>(null);
  const [detailsAccount, setDetailsAccount] = useState<Account | null>(null);
  const [deleteConfirmId, setDeleteConfirmId] = useState<string | null>(null);
  const [isBatchDelete, setIsBatchDelete] = useState(false);

  const [isWarmupConfirmOpen, setIsWarmupConfirmOpen] = useState(false);
  const [warmupTargetAccountId, setWarmupTargetAccountId] = useState<string | null>(null);
  const [isWarmuping, setIsWarmuping] = useState(false);
  const [refreshingIds, setRefreshingIds] = useState<Set<string>>(new Set());
  const [errorAccountId, setErrorAccountId] = useState<string | null>(null);

  const executeSingleWarmup = async (accountId: string) => {
    setRefreshingIds((prev) => {
      const next = new Set(prev);
      next.add(accountId);
      return next;
    });
    try {
      const msg = await warmUpAccount(accountId);
      showToast(msg, "success");
    } catch (error) {
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setRefreshingIds((prev) => {
        const next = new Set(prev);
        next.delete(accountId);
        return next;
      });
    }
  };

  const handleWarmup = (accountId: string) => {
    setWarmupTargetAccountId(accountId);
    setIsWarmupConfirmOpen(true);
  };

  const handleUpdateLabel = async (accountId: string, label: string) => {
    try {
      await updateAccountLabel(accountId, label);
      showToast(t('accounts.label_updated', 'Label updated'), 'success');
    } catch (error) {
      showToast(`${t('common.error')}: ${error}`, 'error');
    }
  };

  const handleWarmupAll = async () => {
    setIsWarmupConfirmOpen(false);
    setIsWarmuping(true);
    try {
      const isBatch = selectedIds.size > 0;
      if (isBatch) {
        const ids = Array.from(selectedIds);
        setRefreshingIds(new Set(ids));
        const results = await Promise.allSettled(
          ids.map((id) => warmUpAccount(id)),
        );
        let successCount = 0;
        results.forEach((r) => {
          if (r.status === "fulfilled") successCount++;
        });
        showToast(
          t("accounts.warmup_batch_triggered", { count: successCount }),
          "success",
        );
      } else {
        const msg = await warmUpAccounts();
        if (msg) {
          showToast(msg, "success");
        } else {
          showToast(
            t("accounts.warmup_all_triggered", "全量预热任务已触发"),
            "success",
          );
        }
      }
    } catch (error) {
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setIsWarmuping(false);
      setRefreshingIds(new Set());
    }
  };

  const fileInputRef = useRef<HTMLInputElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const [containerSize, setContainerSize] = useState({ width: 0, height: 0 });

  useEffect(() => {
    if (!containerRef.current) return;
    const resizeObserver = new ResizeObserver((entries) => {
      for (let entry of entries) {
        setContainerSize({
          width: entry.contentRect.width,
          height: entry.contentRect.height,
        });
      }
    });
    resizeObserver.observe(containerRef.current);
    return () => resizeObserver.disconnect();
  }, []);

  // Pagination State
  const [currentPage, setCurrentPage] = useState(1);
  const [localPageSize, setLocalPageSize] = useState<number | null>(() => {
    const saved = localStorage.getItem("accounts_page_size");
    return saved ? parseInt(saved) : null;
  }); // 本地分页大小状态

  // Save page size preference
  useEffect(() => {
    if (localPageSize !== null) {
      localStorage.setItem("accounts_page_size", localPageSize.toString());
    }
  }, [localPageSize]);

  // 动态计算分页条数
  const ITEMS_PER_PAGE = useMemo(() => {
    // 优先使用本地设置的分页大小
    if (localPageSize && localPageSize > 0) {
      return localPageSize;
    }

    // 其次使用用户配置的固定值
    if (config?.accounts_page_size && config.accounts_page_size > 0) {
      return config.accounts_page_size;
    }

    // 回退到原有的动态计算逻辑
    if (!containerSize.height) return viewMode === "grid" ? 6 : 8;

    if (viewMode === "list") {
      const headerHeight = 36; // 缩深后的表头高度
      const rowHeight = 72; // 包含多行模型信息后的实际行高
      // 计算能容纳多少行, 默认最低 10 行
      const autoFitCount = Math.floor(
        (containerSize.height - headerHeight) / rowHeight,
      );
      return Math.max(10, autoFitCount);
    } else {
      const cardHeight = 180; // AccountCard 实际高度 (含间距)
      const gap = 16; // gap-4

      // 匹配 Tailwind 断点逻辑
      let cols = 1;
      if (containerSize.width >= 1200)
        cols = 4; // xl (约为 1280 左右)
      else if (containerSize.width >= 900)
        cols = 3; // lg (约为 1024 左右)
      else if (containerSize.width >= 600) cols = 2; // md (约为 768 左右)

      const rows = Math.max(
        1,
        Math.floor((containerSize.height + gap) / (cardHeight + gap)),
      );
      return cols * rows;
    }
  }, [localPageSize, config?.accounts_page_size, containerSize, viewMode]);

  useEffect(() => {
    fetchAccounts();
    fetchCurrentAccount();
  }, [fetchAccounts, fetchCurrentAccount]);

  // 保持多客户端（经典款、IDE、CLI）当前活动账号实时感知：挂载、窗口焦点与低频保底对齐
  useEffect(() => {
    fetchActiveClients();

    const handleFocus = () => {
      fetchActiveClients();
    };
    window.addEventListener('focus', handleFocus);

    // [FIX #3726] 移除 5 秒高频暴力轮询，改为 60 秒低频保底，主要依赖 window focus 事件即时感知外部切号
    const timer = setInterval(() => {
      fetchActiveClients();
    }, 60000);

    return () => {
      window.removeEventListener('focus', handleFocus);
      clearInterval(timer);
    };
  }, [fetchActiveClients]);

  // Reset pagination when view mode changes to avoid empty pages or confusion
  useEffect(() => {
    setCurrentPage(1);
  }, [viewMode]);

  // 搜索过滤逻辑 (支持邮箱、账号名称和自定义标签/别名)
  const searchedAccounts = useMemo(() => {
    const lowQuery = searchQuery.trim().toLowerCase();
    if (!lowQuery) return accounts;
    return accounts.filter(
      (a) =>
        a.email.toLowerCase().includes(lowQuery) ||
        (a.name || "").toLowerCase().includes(lowQuery) ||
        (a.custom_label || "").toLowerCase().includes(lowQuery) ||
        parseTags(a.custom_label).some((tag) =>
          tag.toLowerCase().includes(lowQuery)
        )
    );
  }, [accounts, searchQuery]);

  // 计算各筛选状态下的数量 (基于搜索结果)
  const filterCounts = useMemo(() => {
    return {
      all: searchedAccounts.length,
      pro: searchedAccounts.filter((a) => getAccountTier(a) === "pro").length,
      plus: searchedAccounts.filter((a) => getAccountTier(a) === "plus").length,
      ultra: searchedAccounts.filter((a) => getAccountTier(a) === "ultra").length,
      enterprise: searchedAccounts.filter((a) => getAccountTier(a) === "enterprise").length,
      free: searchedAccounts.filter((a) => getAccountTier(a) === "free").length,
      abnormal: searchedAccounts.filter(isAccountAbnormal).length,
    };
  }, [searchedAccounts]);

  // 过滤和搜索最终结果
  const filteredAccounts = useMemo(() => {
    if (filter === "all") return searchedAccounts;
    if (filter === "abnormal") return searchedAccounts.filter(isAccountAbnormal);
    return searchedAccounts.filter((a) => getAccountTier(a) === filter);
  }, [searchedAccounts, filter]);

  const hasDedicatedArgonGroup = useMemo(
    () => hasAnyDedicatedArgonQuota(filteredAccounts),
    [filteredAccounts],
  );

  const sortedAccounts = useMemo(
    () => sortAccounts(filteredAccounts, sortState),
    [filteredAccounts, sortState],
  );

  // Pagination Logic (applied after global sort across all filtered accounts)
  const paginatedAccounts = useMemo(() => {
    const startIndex = (currentPage - 1) * ITEMS_PER_PAGE;
    return sortedAccounts.slice(startIndex, startIndex + ITEMS_PER_PAGE);
  }, [sortedAccounts, currentPage, ITEMS_PER_PAGE]);

  const handlePageChange = (page: number) => {
    setCurrentPage(page);
  };

  // 清空选择当过滤改变 并重置分页
  useEffect(() => {
    setSelectedIds(new Set());
    setCurrentPage(1);
  }, [filter, searchQuery]);

  const handleToggleSelect = (id: string) => {
    const newSet = new Set(selectedIds);
    if (newSet.has(id)) {
      newSet.delete(id);
    } else {
      newSet.add(id);
    }
    setSelectedIds(newSet);
  };

  const handleToggleAll = () => {
    // 全选当前页的所有项
    const currentIds = paginatedAccounts.map((a) => a.id);
    const allSelected = currentIds.every((id) => selectedIds.has(id));

    const newSet = new Set(selectedIds);
    if (allSelected) {
      currentIds.forEach((id) => newSet.delete(id));
    } else {
      currentIds.forEach((id) => newSet.add(id));
    }
    setSelectedIds(newSet);
  };

  const handleAddAccount = async (
    email: string,
    refreshToken: string,
    proxyOptions?: { proxyId?: string; strictProxy?: boolean }
  ) => {
    await addAccount(email, refreshToken, proxyOptions);
  };

  const [switchingAccountId, setSwitchingAccountId] = useState<string | null>(
    null,
  );

  const handleSwitch = async (accountId: string, targetIde?: string) => {
    if (loading || switchingAccountId) return;

    setSwitchingAccountId(accountId);
    console.log("[Accounts] handleSwitch called for:", accountId, "targetIde:", targetIde);
    try {
      await switchAccount(accountId, targetIde);
      showToast(t("common.success"), "success");
    } catch (error) {
      console.error("[Accounts] Switch failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      // Add a small delay for smoother UX
      setTimeout(() => {
        setSwitchingAccountId(null);
      }, 500);
    }
  };

  const handleRefresh = async (accountId: string) => {
    setRefreshingIds((prev) => {
      const next = new Set(prev);
      next.add(accountId);
      return next;
    });
    try {
      await refreshQuota(accountId);
      showToast(t("common.success"), "success");
    } catch (error) {
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setRefreshingIds((prev) => {
        const next = new Set(prev);
        next.delete(accountId);
        return next;
      });
    }
  };

  const handleBatchDelete = () => {
    if (selectedIds.size === 0) return;
    setIsBatchDelete(true);
  };

  const executeBatchDelete = async () => {
    setIsBatchDelete(false);
    try {
      const ids = Array.from(selectedIds);
      console.log("[Accounts] Batch deleting:", ids);
      await deleteAccounts(ids);
      setSelectedIds(new Set());
      console.log("[Accounts] Batch delete success");
      showToast(t("common.success"), "success");
    } catch (error) {
      console.error("[Accounts] Batch delete failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    }
  };

  const handleDelete = (accountId: string) => {
    console.log("[Accounts] Request to delete:", accountId);
    setDeleteConfirmId(accountId);
  };

  const executeDelete = async () => {
    if (!deleteConfirmId) return;

    try {
      console.log("[Accounts] Executing delete for:", deleteConfirmId);
      await deleteAccount(deleteConfirmId);
      console.log("[Accounts] Delete success");
      showToast(t("common.success"), "success");
    } catch (error) {
      console.error("[Accounts] Delete failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setDeleteConfirmId(null);
    }
  };

  const handleToggleProxy = async (accountId: string, currentlyDisabled: boolean) => {
    try {
      const nextEnable = currentlyDisabled;
      await toggleProxyStatus(
        accountId,
        nextEnable,
        nextEnable ? undefined : t("accounts.proxy_disabled_reason_manual"),
      );
      showToast(
        nextEnable
          ? t("accounts.toast.proxy_enabled_single", { defaultValue: "已启用反代" })
          : t("accounts.toast.proxy_disabled_single", { defaultValue: "已停用反代" }),
        "success",
      );
    } catch (error) {
      console.error("[Accounts] Toggle proxy status failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    }
  };

  const handleBatchToggleProxy = async (enable: boolean) => {
    if (selectedIds.size === 0) return;

    try {
      const promises = Array.from(selectedIds).map((id) =>
        toggleProxyStatus(
          id,
          enable,
          enable ? undefined : t("accounts.proxy_disabled_reason_batch"),
        ),
      );
      await Promise.all(promises);
      showToast(
        enable
          ? t("accounts.toast.proxy_enabled", { count: selectedIds.size })
          : t("accounts.toast.proxy_disabled", { count: selectedIds.size }),
        "success",
      );
      setSelectedIds(new Set());
    } catch (error) {
      console.error("[Accounts] Batch toggle proxy status failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    }
  };

  const [isRefreshing, setIsRefreshing] = useState(false);
  const [isRefreshConfirmOpen, setIsRefreshConfirmOpen] = useState(false);

  const handleRefreshClick = () => {
    setIsRefreshConfirmOpen(true);
  };

  const executeRefresh = async () => {
    setIsRefreshConfirmOpen(false);
    setIsRefreshing(true);
    try {
      const isBatch = selectedIds.size > 0;
      let successCount = 0;
      let failedCount = 0;
      const details: string[] = [];

      if (isBatch) {
        // 批量刷新选中
        const ids = Array.from(selectedIds);
        setRefreshingIds(new Set(ids));

        const results = await Promise.allSettled(
          ids.map((id) => refreshQuota(id)),
        );

        results.forEach((result, index) => {
          const id = ids[index];
          const email = accounts.find((a) => a.id === id)?.email || id;
          if (result.status === "fulfilled") {
            successCount++;
          } else {
            failedCount++;
            details.push(`${email}: ${result.reason}`);
          }
        });
      } else {
        // 刷新所有
        setRefreshingIds(new Set(accounts.map((a) => a.id)));
        const stats = await useAccountStore.getState().refreshAllQuotas();
        if (stats) {
          successCount = stats.success;
          failedCount = stats.failed;
          details.push(...stats.details);
        }
      }

      if (failedCount === 0) {
        showToast(
          t("accounts.refresh_selected", { count: successCount }),
          "success",
        );
      } else {
        showToast(
          `${t("common.success")}: ${successCount}, ${t("common.error")}: ${failedCount}`,
          "warning",
        );
        // You might want to show details in a different way, but for toast, keep it simple or use a "view details" action if supported.
        // For now, simpler toast is better than a huge alert.
        if (details.length > 0) {
          console.warn("Refresh failures:", details);
        }
      }
    } catch (error) {
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setIsRefreshing(false);
      setRefreshingIds(new Set());
    }
  };

  const exportAccountsToJson = async (accountsToExport: Account[]) => {
    try {
      if (accountsToExport.length === 0) {
        showToast(t("dashboard.toast.export_no_accounts"), "warning");
        return;
      }

      // 1. Get export data from API (contains refresh_token)
      const accountIds = accountsToExport.map((acc) => acc.id);
      const response = await exportAccounts(accountIds);

      if (!response.accounts || response.accounts.length === 0) {
        showToast(t("dashboard.toast.export_no_accounts"), "warning");
        return;
      }

      const exportData = response.accounts;
      const content = JSON.stringify(exportData, null, 2);
      const fileName = `antigravity_accounts_${new Date().toISOString().split("T")[0]}.json`;

      // 2. Determine Path & Export
      if (isTauri()) {
        let path: string | null = null;
        const { join } = await import("@tauri-apps/api/path");

        if (config?.default_export_path) {
          // Use default path
          path = await join(config.default_export_path, fileName);
        } else {
          // Use Native Dialog
          const { save } = await import("@tauri-apps/plugin-dialog");
          path = await save({
            filters: [
              {
                name: "JSON",
                extensions: ["json"],
              },
            ],
            defaultPath: fileName,
          });
        }

        if (!path) return; // Cancelled

        // 3. Write File
        await invoke("save_text_file", { path, content });
        showToast(`${t("common.success")} ${path}`, "success");
      } else {
        // Web 模式：使用浏览器下载
        const blob = new Blob([content], { type: "application/json" });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = fileName;
        document.body.appendChild(a);
        a.click();
        document.body.removeChild(a);
        URL.revokeObjectURL(url);
        showToast(
          t("dashboard.toast.export_success", { path: fileName }),
          "success",
        );
      }
    } catch (error: any) {
      console.error("Export failed:", error);
      showToast(`${t("common.error")}: ${error}`, "error");
    }
  };

  const handleExport = () => {
    const idsToExport =
      selectedIds.size > 0
        ? Array.from(selectedIds)
        : accounts.map((a) => a.id);

    const accountsToExport = accounts.filter((a) => idsToExport.includes(a.id));
    exportAccountsToJson(accountsToExport);
  };

  const handleExportOne = (accountId: string) => {
    const account = accounts.find((a) => a.id === accountId);
    if (account) {
      exportAccountsToJson([account]);
    }
  };

  const [isCopyingSelected, setIsCopyingSelected] = useState(false);
  const handleCopySelectedCredentials = async () => {
    if (selectedIds.size === 0 || isCopyingSelected) return;
    try {
      setIsCopyingSelected(true);
      const response = await exportAccounts(Array.from(selectedIds));
      if (response.accounts && response.accounts.length > 0) {
        const content = JSON.stringify(response.accounts, null, 2);
        const ok = await copyToClipboard(content);
        if (ok) {
          showToast(
            t("accounts.selected_credentials_copied", {
              count: response.accounts.length,
              defaultValue: `Copied ${response.accounts.length} account credentials to clipboard`,
            }),
            "success",
          );
        }
      } else {
        showToast(
          t("accounts.no_credentials_found", "No account credentials found"),
          "warning",
        );
      }
    } catch (error) {
      showToast(`${t("common.error")}: ${error}`, "error");
    } finally {
      setIsCopyingSelected(false);
    }
  };

  const parseImportEntries = (content: string): ImportAccountEntry[] => {
    let raw: any;
    try {
      raw = JSON.parse(content);
    } catch {
      return [];
    }

    const list: any[] = [];
    if (Array.isArray(raw)) {
      list.push(...raw);
    } else if (raw && typeof raw === 'object') {
      if (Array.isArray(raw.accounts)) {
        list.push(...raw.accounts);
      } else if (raw.accounts && typeof raw.accounts === 'object') {
        list.push(...Object.values(raw.accounts));
      } else {
        list.push(...Object.values(raw));
      }
    }

    const results: ImportAccountEntry[] = [];
    for (const item of list) {
      if (!item || typeof item !== 'object') continue;
      const email = item.email || item.name || '';
      const refreshToken =
        item.refresh_token ||
        (item.token && typeof item.token === 'object' ? item.token.refresh_token : '') ||
        '';
      if (refreshToken && typeof refreshToken === 'string' && refreshToken.startsWith('1//')) {
        results.push({ email, refresh_token: refreshToken });
      }
    }
    return results;
  };

  const isWorkbuddyImportJson = (content: string): boolean => {
    try {
      const parsed = JSON.parse(content.replace(/^\uFEFF/, ""));
      const items = Array.isArray(parsed)
        ? parsed
        : parsed && typeof parsed === "object" && Array.isArray(parsed.accounts)
          ? parsed.accounts
          : parsed && typeof parsed === "object"
            ? [parsed]
            : [];
      return items.some((item: any) => {
        if (!item || typeof item !== "object") return false;
        const domain = String(item.domain ?? item.auth?.domain ?? "").toLowerCase();
        const id = String(item.id ?? "").toLowerCase();
        if (
          id.startsWith("workbuddy") ||
          domain.includes("workbuddy") ||
          domain.includes("codebuddy")
        ) {
          return true;
        }
        return Boolean(
          (item.auth?.accessToken && item.account?.uid) ||
            (item.auth_raw?.auth?.accessToken && (item.uid || item.access_token)),
        );
      });
    } catch {
      return false;
    }
  };

  const isFreepiImportJson = (content: string): boolean => {
    try {
      const parsed = JSON.parse(content.replace(/^\uFEFF/, ""));
      const items = Array.isArray(parsed)
        ? parsed
        : parsed && typeof parsed === "object" && Array.isArray(parsed.accounts)
          ? parsed.accounts
          : parsed && typeof parsed === "object" && Array.isArray(parsed.data)
            ? parsed.data
            : parsed && typeof parsed === "object"
              ? [parsed]
              : [];
      return items.some((item: any) => {
        if (!item || typeof item !== "object") return false;
        const issuer = String(item.issuer ?? "").toLowerCase();
        const id = String(item.id ?? "").toLowerCase();
        if (issuer.includes("freepi.ai") || id.startsWith("freepi")) {
          return true;
        }
        return Boolean(
          item.token &&
            (item.remaining_credits_today !== undefined ||
              item.allowance_credits !== undefined ||
              item.handle !== undefined),
        );
      });
    } catch {
      return false;
    }
  };

  const isQwenImportJson = (content: string): boolean => {
    try {
      const parsed = JSON.parse(content.replace(/^\uFEFF/, ""));
      const items = Array.isArray(parsed)
        ? parsed
        : parsed && typeof parsed === "object" && Array.isArray(parsed.accounts)
          ? parsed.accounts
          : parsed && typeof parsed === "object"
            ? [parsed]
            : [];
      return items.some((item: any) => {
        if (!item || typeof item !== "object") return false;
        const id = String(item.id ?? "").toLowerCase();
        const issuer = String(item.issuer ?? "").toLowerCase();
        const origin = String(
          item.inference_origin ??
            item.inferenceOrigin ??
            item.base_url ??
            item.baseUrl ??
            item.resource_url ??
            item.resourceUrl ??
            "",
        ).toLowerCase();
        const region = String(item.region ?? "").toLowerCase();
        if (
          id.startsWith("qwen_") ||
          issuer.includes("chat.qwen.ai") ||
          origin.includes("qwen.ai") ||
          origin.includes("dashscope")
        ) {
          return true;
        }
        return Boolean(
          (item.api_key || item.apiKey) &&
            ["intl", "cn", "us", "portal"].includes(region),
        );
      });
    } catch {
      return false;
    }
  };

  const isCodexImportJson = (content: string): boolean => {
    try {
      const parsed = JSON.parse(content.replace(/^\uFEFF/, ""));
      const items = Array.isArray(parsed)
        ? parsed
        : parsed && typeof parsed === "object" && Array.isArray(parsed.accounts)
          ? parsed.accounts
          : parsed && typeof parsed === "object"
            ? [parsed]
            : [];
      return items.some((item: any) => {
        if (!item || typeof item !== "object") return false;
        const mode = String(item.auth_mode ?? item.authMode ?? "").toLowerCase();
        return Boolean(
          item.tokens?.access_token ||
            item.tokens?.accessToken ||
            item.access_token ||
            item.accessToken ||
            ["oauth", "chatgpt", "chatgptauthtokens", "chatgpt_auth_tokens"].includes(mode),
        );
      });
    } catch {
      return false;
    }
  };

  const processImportData = async (content: string, sourcePath?: string) => {
    const validEntries = parseImportEntries(content);
    if (validEntries.length === 0) {
      if (isWorkbuddyImportJson(content)) {
        try {
          const result = await invoke<{
            imported: number;
            updated: number;
            unchanged: number;
            rejected: string[];
          }>("import_workbuddy_accounts", { jsonContent: content });
          await useWorkbuddyAccountStore.getState().loadAccounts();
          if (
            result.imported === 0 &&
            result.updated === 0 &&
            result.unchanged === 0 &&
            result.rejected.length > 0
          ) {
            showToast(result.rejected[0], "error");
          } else {
            showToast(
              t("workbuddy_accounts.import_summary", {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
              }),
              "success",
            );
          }
        } catch (error) {
          showToast(String(error), "error");
        }
        return;
      }
      if (isFreepiImportJson(content)) {
        try {
          const result = await invoke<{
            imported: number;
            updated: number;
            unchanged: number;
            rejected: string[];
          }>("import_freepi_accounts", { jsonContent: content });
          await useFreepiAccountStore.getState().loadAccounts();
          if (
            result.imported === 0 &&
            result.updated === 0 &&
            result.unchanged === 0 &&
            result.rejected.length > 0
          ) {
            showToast(result.rejected[0], "error");
          } else {
            showToast(
              t("freepi_accounts.import_summary", {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
              }),
              "success",
            );
          }
        } catch (error) {
          showToast(String(error), "error");
        }
        return;
      }
      if (isQwenImportJson(content)) {
        try {
          const result = await invoke<{
            imported: number;
            updated: number;
            unchanged: number;
            rejected: string[];
          }>("import_qwen_accounts", { jsonContent: content });
          await useQwenAccountStore.getState().loadAccounts();
          if (
            result.imported === 0 &&
            result.updated === 0 &&
            result.unchanged === 0 &&
            result.rejected.length > 0
          ) {
            showToast(result.rejected[0], "error");
          } else {
            showToast(
              t("qwen_accounts.import_summary", {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
              }),
              "success",
            );
          }
        } catch (error) {
          showToast(String(error), "error");
        }
        return;
      }
      if (isCodexImportJson(content)) {
        try {
          const result = await invoke<{
            imported: number;
            updated: number;
            unchanged: number;
            rejected: string[];
          }>("import_codex_accounts", { jsonContent: content });
          await useCodexAccountStore.getState().loadAccounts();
          if (
            result.imported === 0 &&
            result.updated === 0 &&
            result.unchanged === 0 &&
            result.rejected.length > 0
          ) {
            showToast(result.rejected[0], "error");
          } else {
            showToast(
              t("codex_accounts.import_summary", {
                imported: result.imported,
                updated: result.updated,
                unchanged: result.unchanged,
              }),
              "success",
            );
          }
        } catch (error) {
          showToast(String(error), "error");
        }
        return;
      }
      showToast(t("accounts.import_invalid_format"), "error");
      return;
    }

    // [FIX #3726] 如果是通过本地文件路径导入，自动创建 <filepath>-backup 备份，确保失败随时可重新导入
    if (sourcePath && isTauri()) {
      try {
        const backupPath = `${sourcePath}-backup`;
        await invoke("save_text_file", { path: backupPath, content });
        console.log(`[Import] Created backup at ${backupPath}`);
      } catch (err) {
        console.warn("[Import] Failed to create source file backup:", err);
      }
    }

    setImportProgress({
      current: 0,
      total: validEntries.length,
      success: 0,
      failed: 0,
    });

    try {
      const result = await batchImportAccounts(validEntries);
      if (result.failed === 0) {
        showToast(
          t("accounts.import_success", { count: result.success }),
          "success",
        );
      } else if (result.success > 0) {
        showToast(
          t("accounts.import_partial", {
            success: result.success,
            fail: result.failed,
          }),
          "warning",
        );
      } else {
        showToast(
          t("accounts.import_fail", { error: result.errors[0] || "All accounts failed to import" }),
          "error",
        );
      }
    } catch (error) {
      console.error("Batch import failed:", error);
      showToast(t("accounts.import_fail", { error: String(error) }), "error");
    } finally {
      setImportProgress(null);
    }
  };

  const handleImportJson = async () => {
    if (isTauri()) {
      try {
        const { open } = await import("@tauri-apps/plugin-dialog");
        const selected = await open({
          multiple: false,
          filters: [
            {
              name: "JSON",
              extensions: ["json"],
            },
          ],
        });
        if (!selected || typeof selected !== "string") return;

        const content: string = await invoke("read_text_file", {
          path: selected,
        });
        await processImportData(content, selected);
      } catch (error) {
        console.error("Import failed:", error);
        showToast(t("accounts.import_fail", { error: String(error) }), "error");
      }
    } else {
      // Web 模式: 触发隐藏的 file input
      fileInputRef.current?.click();
    }
  };

  const handleFileChange = async (
    event: React.ChangeEvent<HTMLInputElement>,
  ) => {
    const file = event.target.files?.[0];
    if (!file) return;

    try {
      const content = await file.text();
      await processImportData(content);
    } catch (error) {
      console.error("Import failed:", error);
      showToast(t("accounts.import_fail", { error: String(error) }), "error");
    } finally {
      // 重置 input,允许重复选择同一文件
      event.target.value = "";
    }
  };

  const handleViewDetails = (accountId: string) => {
    const account = accounts.find((a) => a.id === accountId);
    if (account) {
      setDetailsAccount(account);
    }
  };
  const handleViewDevice = (accountId: string) => {
    const account = accounts.find((a) => a.id === accountId);
    if (account) {
      setDeviceAccount(account);
    }
  };

  return (
    <div className="h-full w-full overflow-y-auto">
      <motion.div
        initial={{ opacity: 0, y: 10 }}
        animate={{ opacity: 1, y: 0 }}
        transition={{ duration: 0.2, ease: "easeOut" }}
        className="min-h-full flex flex-col p-5 gap-4 max-w-7xl mx-auto w-full"
      >
      {/* 测试按钮 - 在最顶部 */}
      <input
        ref={fileInputRef}
        type="file"
        accept=".json,application/json"
        style={{ display: "none" }}
        onChange={handleFileChange}
      />

      {/* 顶部工具栏:搜索、过滤和操作按钮 */}
      <div className="flex-none flex flex-wrap items-center gap-2">
        {/* 搜索框 - 响应式:大屏显示输入框,小屏显示图标 */}
        <div className="hidden lg:block flex-none w-36 xl:w-44 relative transition-all focus-within:w-48">
          <Search className="absolute left-3 top-1/2 transform -translate-y-1/2 w-4 h-4 text-gray-400" />
          <input
            type="text"
            placeholder={t('accounts.search_placeholder')}
            className="w-full pl-9 pr-4 py-2 bg-white dark:bg-base-100 text-sm text-gray-900 dark:text-base-content border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent placeholder:text-gray-400 dark:placeholder:text-gray-500"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
          />
        </div>

        {/* 搜索按钮 - 小屏显示 */}
        <div className="lg:hidden relative">
          {!isSearchExpanded ? (
            <button
              onClick={() => {
                setIsSearchExpanded(true);
                setTimeout(() => searchInputRef.current?.focus(), 100);
              }}
              className="p-2 bg-gray-100 dark:bg-base-200 hover:bg-gray-200 dark:hover:bg-base-100 rounded-lg transition-colors"
              title={t('accounts.search_placeholder')}
            >
              <Search className="w-4 h-4 text-gray-600 dark:text-gray-300" />
            </button>
          ) : (
            <div className="absolute left-0 top-0 z-10 w-64 flex items-center gap-1">
              <div className="flex-1 relative">
                <Search className="absolute left-3 top-1/2 transform -translate-y-1/2 w-4 h-4 text-gray-400" />
                <input
                  ref={searchInputRef}
                  type="text"
                  placeholder={t('accounts.search_placeholder')}
                  className="w-full pl-9 pr-4 py-2 bg-white dark:bg-base-100 text-sm text-gray-900 dark:text-base-content border border-gray-200 dark:border-base-300 rounded-lg focus:outline-none focus:ring-2 focus:ring-blue-500 focus:border-transparent placeholder:text-gray-400 dark:placeholder:text-gray-500 shadow-lg"
                  value={searchQuery}
                  onChange={(e) => setSearchQuery(e.target.value)}
                  onBlur={() => setIsSearchExpanded(false)}
                />
              </div>
            </div>
          )}
        </div>

        {/* 视图切换按钮组 */}
        <div className="flex gap-1 bg-gray-100 dark:bg-base-200 p-1 rounded-lg shrink-0">
          <button
            className={cn(
              "p-1.5 rounded-md transition-all",
              viewMode === "list"
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content",
            )}
            onClick={() => setViewMode("list")}
            aria-pressed={viewMode === "list"}
            title={t("accounts.views.list")}
          >
            <List className="w-4 h-4" />
          </button>
          <button
            className={cn(
              "p-1.5 rounded-md transition-all",
              viewMode === "grid"
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content",
            )}
            onClick={() => setViewMode("grid")}
            aria-pressed={viewMode === "grid"}
            title={t("accounts.views.grid")}
          >
            <LayoutGrid className="w-4 h-4" />
          </button>
        </div>

        {viewMode === "grid" && (
          <div className="flex items-center gap-1 shrink-0">
            <select
              aria-label={t("accounts.table.quota_sort_target", "Quota sort target")}
              value={sortState.quotaMetric}
              onChange={(e) => handleQuotaMetricChange(e.target.value as QuotaSortMetric)}
              className="cursor-pointer min-h-[28px] px-2 py-1 rounded-lg text-[11px] font-medium border border-gray-500 dark:border-gray-500 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-200 [color-scheme:light] dark:[color-scheme:dark] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500"
            >
              <option value="gemini_5h">{t("accounts.table.sort_metric_gemini_5h", "Gemini · 5H")}</option>
              <option value="gemini_weekly">{t("accounts.table.sort_metric_gemini_weekly", "Gemini · Weekly")}</option>
              <option value="claude_5h">{t("accounts.table.sort_metric_claude_5h", "Claude/GPT · 5H")}</option>
              <option value="claude_weekly">{t("accounts.table.sort_metric_claude_weekly", "Claude/GPT · Weekly")}</option>
              {(hasDedicatedArgonGroup || sortState.quotaMetric === "argon_weekly") && (
                <option value="argon_weekly">{t("accounts.table.sort_metric_argon_weekly", "Gemini 4 · Weekly")}</option>
              )}
              <option value="reset_time">{t("accounts.table.sort_metric_reset_time", "Earliest Reset")}</option>
            </select>
            <button
              type="button"
              onClick={() => handleSortToggle("quota")}
              aria-pressed={sortState.key === "quota"}
              aria-label={t("accounts.table.quota", "Model Quota")}
              className={cn(
                "cursor-pointer min-h-[28px] px-2 py-1 rounded-lg border text-[11px] font-medium inline-flex items-center gap-1 transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-blue-500",
                sortState.key === "quota"
                  ? "border-blue-500 dark:border-blue-400 bg-blue-50 dark:bg-blue-950/40 text-blue-700 dark:text-blue-300"
                  : "border-gray-500 dark:border-gray-500 bg-white dark:bg-base-100 text-gray-700 dark:text-gray-200 hover:border-blue-500",
              )}
              title={t("accounts.table.quota", "Model Quota")}
            >
              {sortState.key === "quota" ? (
                sortState.direction === "asc" ? (
                  <ArrowUp className="w-3.5 h-3.5" aria-hidden="true" />
                ) : (
                  <ArrowDown className="w-3.5 h-3.5" aria-hidden="true" />
                )
              ) : (
                <ArrowUpDown className="w-3.5 h-3.5" aria-hidden="true" />
              )}
            </button>
          </div>
        )}

        {/* 过滤按钮组 - 图标化响应式 */}
        <div className="flex gap-0.5 bg-gray-100/80 dark:bg-base-200 p-1 rounded-xl border border-gray-200/50 dark:border-white/5 shrink-0">
          {/* 全部 */}
          <button
            className={cn(
              "px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all flex items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'all'
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('all')}
            title={`${t('accounts.all')} (${filterCounts.all})`}
          >
            <span className="hidden md:inline">{t('accounts.all')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'all'
                ? "bg-blue-100 dark:bg-blue-500/20 text-blue-600 dark:text-blue-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.all}
            </span>
          </button>

          {/* PRO */}
          <button
            className={cn(
              "px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all flex items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'pro'
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('pro')}
            title={`${t('accounts.pro')} (${filterCounts.pro})`}
          >
            <span className="hidden md:inline">{t('accounts.pro')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'pro'
                ? "bg-blue-100 dark:bg-blue-500/20 text-blue-600 dark:text-blue-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.pro}
            </span>
          </button>

          {/* PLUS */}
          {(filterCounts.plus > 0 || filter === 'plus') && (
          <button
            className={cn(
              "flex px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'plus'
                ? "bg-white dark:bg-base-100 text-teal-600 dark:text-teal-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('plus')}
            title={`${t('accounts.plus', 'PLUS')} (${filterCounts.plus})`}
          >
            <span className="hidden md:inline">{t('accounts.plus', 'PLUS')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'plus'
                ? "bg-teal-100 dark:bg-teal-500/20 text-teal-600 dark:text-teal-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.plus}
            </span>
          </button>
          )}

          {/* ULTRA */}
          {(filterCounts.ultra > 0 || filter === 'ultra') && (
          <button
            className={cn(
              "flex px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'ultra'
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('ultra')}
            title={`${t('accounts.ultra')} (${filterCounts.ultra})`}
          >
            <span className="hidden md:inline">{t('accounts.ultra')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'ultra'
                ? "bg-blue-100 dark:bg-blue-500/20 text-blue-600 dark:text-blue-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.ultra}
            </span>
          </button>
          )}

          {/* ENTERPRISE */}
          {(filterCounts.enterprise > 0 || filter === 'enterprise') && (
          <button
            className={cn(
              "flex px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'enterprise'
                ? "bg-white dark:bg-base-100 text-emerald-600 dark:text-emerald-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('enterprise')}
            title={`ENTERPRISE (${filterCounts.enterprise})`}
          >
            <span className="hidden md:inline">ENTERPRISE</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'enterprise'
                ? "bg-emerald-100 dark:bg-emerald-500/20 text-emerald-600 dark:text-emerald-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.enterprise}
            </span>
          </button>
          )}

          {/* FREE */}
          <button
            className={cn(
              "flex px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'free'
                ? "bg-white dark:bg-base-100 text-blue-600 dark:text-blue-400 shadow-sm ring-1 ring-black/5"
                : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('free')}
            title={`${t('accounts.free')} (${filterCounts.free})`}
          >
            <span className="hidden md:inline">{t('accounts.free')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'free'
                ? "bg-blue-100 dark:bg-blue-500/20 text-blue-600 dark:text-blue-400"
                : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.free}
            </span>
          </button>

          {/* 异常 / 封禁 */}
          <button
            className={cn(
              "flex px-2 md:px-2.5 py-1.5 rounded-lg text-[11px] font-semibold transition-all items-center gap-1 whitespace-nowrap shrink-0",
              filter === 'abnormal'
                ? "bg-white dark:bg-base-100 text-rose-600 dark:text-rose-400 shadow-sm ring-1 ring-rose-500/20"
                : filterCounts.abnormal > 0
                  ? "text-rose-600 dark:text-rose-400 hover:text-rose-700 hover:bg-rose-50/50 dark:hover:bg-rose-950/20"
                  : "text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-base-content hover:bg-white/40"
            )}
            onClick={() => setFilter('abnormal')}
            title={`${t('accounts.filter_abnormal', '异常/封禁')} (${filterCounts.abnormal})`}
          >
            <span className="hidden md:inline">{t('accounts.filter_abnormal', '异常')}</span>
            <span className={cn(
              "px-1.5 py-0.5 rounded-md text-[10px] font-bold transition-colors",
              filter === 'abnormal'
                ? "bg-rose-100 dark:bg-rose-500/20 text-rose-600 dark:text-rose-400"
                : filterCounts.abnormal > 0
                  ? "bg-rose-100/80 dark:bg-rose-900/40 text-rose-600 dark:text-rose-400 font-extrabold"
                  : "bg-gray-200 dark:bg-gray-700 text-gray-500 dark:text-gray-400"
            )}>
              {filterCounts.abnormal}
            </span>
          </button>
        </div>

        <div className="flex-1 min-w-[8px]" />

        {/* 操作按钮组 */}
        <div className="flex items-center gap-1.5 shrink-0">
          <AddAccountDialog
            onAdd={handleAddAccount}
            onAddCodex={() => setImportingCodex(true)}
            onAddWorkbuddy={() => setImportingWorkbuddy(true)}
            onAddFreepi={() => setImportingFreepi(true)}
            onAddQwen={() => setImportingQwen(true)}
            onAddZcode={() => setImportingZcode(true)}
            showText={false}
          />

          <RefreshMenuControl
            onRefresh={handleRefreshClick}
            isRefreshing={isRefreshing}
            selectedCount={selectedIds.size}
          />

          <button
            className={cn(
              "px-2.5 py-2 bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 text-xs font-medium rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors flex items-center gap-1.5 shadow-2xs",
              isWarmuping && "opacity-60 cursor-not-allowed",
            )}
            onClick={() => {
              setWarmupTargetAccountId(null);
              setIsWarmupConfirmOpen(true);
            }}
            disabled={isWarmuping}
            title={
              selectedIds.size > 0
                ? t("accounts.warmup_selected", { count: selectedIds.size })
                : t("accounts.warmup_all", "一键预热所有账号")
            }
          >
            <Sparkles
              className={cn(
                "w-3.5 h-3.5 text-amber-500",
                isWarmuping && "animate-pulse",
              )}
            />
            <span className="hidden xl:inline">
              {isWarmuping
                ? t("common.loading")
                : selectedIds.size > 0
                  ? t("accounts.warmup_selected", { count: selectedIds.size })
                  : t("accounts.warmup_all", "一键预热")}
            </span>
          </button>

          <div className="w-px h-4 bg-gray-200 dark:bg-gray-700 self-center mx-0.5 shrink-0"></div>

          <button
            className="px-2.5 py-2 bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 text-xs font-medium rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors flex items-center gap-1.5 shadow-2xs"
            onClick={handleImportJson}
            title={t("accounts.import_json")}
          >
            <Upload className="w-3.5 h-3.5" />
            <span className="hidden lg:inline">
              {t("accounts.import_json")}
            </span>
          </button>

          <button
            className="px-2.5 py-2 bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 text-gray-700 dark:text-gray-200 text-xs font-medium rounded-lg hover:bg-gray-50 dark:hover:bg-base-200 transition-colors flex items-center gap-1.5 shadow-2xs"
            onClick={handleExport}
            title={
              selectedIds.size > 0
                ? t("accounts.export_selected", { count: selectedIds.size })
                : t("common.export")
            }
          >
            <Download className="w-3.5 h-3.5" />
            <span className="hidden lg:inline">
              {selectedIds.size > 0
                ? t("accounts.export_selected", { count: selectedIds.size })
                : t("common.export")}
            </span>
          </button>
        </div>
      </div>

      {/* 批量选择上下文操作栏 */}
      {selectedIds.size > 0 && (
        <div
          role="region"
          aria-label={t("accounts.selected_count", {
            count: selectedIds.size,
            defaultValue: "{{count}} selected",
          })}
          className="flex-none flex flex-wrap items-center justify-between gap-2 px-3 py-2 rounded-xl border border-blue-200/70 dark:border-blue-500/20 bg-blue-50/60 dark:bg-blue-950/25"
        >
          <div className="flex items-center gap-2">
            <span className="px-2 py-0.5 rounded-md bg-blue-100 dark:bg-blue-500/20 text-xs font-semibold text-blue-700 dark:text-blue-300">
              {t("accounts.selected_count", {
                count: selectedIds.size,
                defaultValue: "{{count}} selected",
              })}
            </span>
            <button
              type="button"
              onClick={() => setSelectedIds(new Set())}
              className="px-2 py-1 rounded-md text-xs font-medium text-gray-600 dark:text-gray-300 hover:text-gray-900 dark:hover:text-white hover:bg-black/5 dark:hover:bg-white/10 transition-colors"
            >
              {t("accounts.clear_selection", "Clear")}
            </button>
          </div>

          <div className="flex flex-wrap items-center gap-1.5">
            <button
              type="button"
              onClick={() => handleBatchToggleProxy(true)}
              className="px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 hover:border-emerald-300 dark:hover:border-emerald-700/60 hover:bg-emerald-50/50 dark:hover:bg-emerald-950/30 text-gray-700 dark:text-gray-200 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs"
              title={t("accounts.enable_proxy_selected", {
                count: selectedIds.size,
              })}
            >
              <ToggleRight className="w-3.5 h-3.5 text-emerald-500" />
              <span>
                {t("accounts.enable_proxy_selected", {
                  count: selectedIds.size,
                })}
              </span>
            </button>

            <button
              type="button"
              onClick={() => handleBatchToggleProxy(false)}
              className="px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 hover:border-amber-300 dark:hover:border-amber-700/60 hover:bg-amber-50/50 dark:hover:bg-amber-950/30 text-gray-700 dark:text-gray-200 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs"
              title={t("accounts.disable_proxy_selected", {
                count: selectedIds.size,
              })}
            >
              <ToggleLeft className="w-3.5 h-3.5 text-amber-500" />
              <span>
                {t("accounts.disable_proxy_selected", {
                  count: selectedIds.size,
                })}
              </span>
            </button>

            <button
              type="button"
              onClick={() => {
                setWarmupTargetAccountId(null);
                setIsWarmupConfirmOpen(true);
              }}
              disabled={isWarmuping}
              className={cn(
                "px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 hover:bg-gray-50 dark:hover:bg-base-200 text-gray-700 dark:text-gray-200 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs",
                isWarmuping && "opacity-60 cursor-not-allowed",
              )}
              title={t("accounts.warmup_selected", { count: selectedIds.size })}
            >
              <Sparkles
                className={cn(
                  "w-3.5 h-3.5 text-amber-500",
                  isWarmuping && "animate-pulse",
                )}
              />
              <span>
                {t("accounts.warmup_selected", { count: selectedIds.size })}
              </span>
            </button>

            <button
              type="button"
              onClick={handleCopySelectedCredentials}
              disabled={isCopyingSelected}
              className={cn(
                "px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 hover:border-blue-300 dark:hover:border-blue-700/60 hover:bg-blue-50/50 dark:hover:bg-blue-950/30 text-gray-700 dark:text-gray-200 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs",
                isCopyingSelected && "opacity-60 cursor-not-allowed",
              )}
              title={t(
                "accounts.copy_selected_credentials_tooltip",
                "Copy all selected account credentials (JSON)",
              )}
            >
              <BookCopy className="w-3.5 h-3.5 text-blue-500" />
              <span>
                {t("accounts.copy_selected_credentials", "Copy All Credentials")}
              </span>
            </button>

            <button
              type="button"
              onClick={handleExport}
              className="px-2.5 py-1.5 rounded-lg bg-white dark:bg-base-100 border border-gray-200 dark:border-base-300 hover:bg-gray-50 dark:hover:bg-base-200 text-gray-700 dark:text-gray-200 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs"
              title={t("accounts.export_selected", {
                count: selectedIds.size,
              })}
            >
              <Download className="w-3.5 h-3.5 text-gray-500 dark:text-gray-400" />
              <span>
                {t("accounts.export_selected", { count: selectedIds.size })}
              </span>
            </button>

            <div className="w-px h-4 bg-gray-200 dark:bg-white/10 mx-0.5" />

            <button
              type="button"
              onClick={handleBatchDelete}
              className="px-2.5 py-1.5 rounded-lg bg-rose-50 dark:bg-rose-950/40 text-rose-600 dark:text-rose-400 border border-rose-200/80 dark:border-rose-800/50 hover:bg-rose-100 dark:hover:bg-rose-900/50 text-xs font-medium transition-colors flex items-center gap-1.5 shadow-2xs"
              title={t("accounts.delete_selected", {
                count: selectedIds.size,
              })}
            >
              <Trash2 className="w-3.5 h-3.5" />
              <span>
                {t("accounts.delete_selected", { count: selectedIds.size })}
              </span>
            </button>
          </div>
        </div>
      )}

      {/* 账号列表内容区域 */}
      <CodexAccountsPanel importing={importingCodex} onCloseImport={closeImportCodex} />
      <WorkbuddyAccountsPanel importing={importingWorkbuddy} onCloseImport={closeImportWorkbuddy} />
      <FreepiAccountsPanel importing={importingFreepi} onCloseImport={closeImportFreepi} />
      <QwenAccountsPanel importing={importingQwen} onCloseImport={closeImportQwen} />
      <ZcodeAccountsPanel importing={importingZcode} onCloseImport={closeImportZcode} />
      <div className="flex-1 min-h-[360px] relative" ref={containerRef}>
        {viewMode === "list" ? (
          <div className="h-full bg-white dark:bg-base-100 rounded-2xl shadow-sm border border-gray-100 dark:border-base-200 flex flex-col overflow-hidden">
            <div className="flex-1 overflow-y-auto">
              <AccountTable
                accounts={paginatedAccounts}
                selectedIds={selectedIds}
                refreshingIds={refreshingIds}
                onToggleSelect={handleToggleSelect}
                onToggleAll={handleToggleAll}
                currentAccountId={currentAccount?.id || null}
                activeClients={activeClients}
                switchingAccountId={switchingAccountId}
                onSwitch={handleSwitch}
                onRefresh={handleRefresh}
                onViewDevice={handleViewDevice}
                onViewDetails={handleViewDetails}
                onExport={handleExportOne}
                onDelete={handleDelete}
                onToggleProxy={(id) =>
                  handleToggleProxy(
                    id,
                    !!accounts.find((a) => a.id === id)?.proxy_disabled,
                  )
                }
                onReorder={reorderAccounts}
                onWarmup={handleWarmup}
                onUpdateLabel={handleUpdateLabel}
                onViewError={(id: string) => setErrorAccountId(id)}
                sortState={sortState}
                hasArgonQuotaGroup={hasDedicatedArgonGroup}
                onSortToggle={handleSortToggle}
                onQuotaMetricChange={handleQuotaMetricChange}
                totalSortedCount={sortedAccounts.length}
              />
            </div>
          </div>
        ) : (
          <div className="h-full overflow-y-auto">
            <AccountGrid
              accounts={paginatedAccounts}
              selectedIds={selectedIds}
              refreshingIds={refreshingIds}
              onToggleSelect={handleToggleSelect}
              currentAccountId={currentAccount?.id || null}
              activeClients={activeClients}
              switchingAccountId={switchingAccountId}
              onSwitch={handleSwitch}
              onRefresh={handleRefresh}
              onViewDevice={handleViewDevice}
              onViewDetails={handleViewDetails}
              onExport={handleExportOne}
              onDelete={handleDelete}
              onToggleProxy={(id) =>
                handleToggleProxy(
                  id,
                  !!accounts.find((a) => a.id === id)?.proxy_disabled,
                )
              }
              onWarmup={handleWarmup}
              onUpdateLabel={handleUpdateLabel}
              onViewError={(id: string) => setErrorAccountId(id)}
            />
          </div>
        )}
      </div>

      {/* 极简分页 - 无边框浮动样式 */}
      {filteredAccounts.length > 0 && (
        <div className="flex-none">
          <Pagination
            currentPage={currentPage}
            totalPages={Math.ceil(filteredAccounts.length / ITEMS_PER_PAGE)}
            onPageChange={handlePageChange}
            totalItems={filteredAccounts.length}
            itemsPerPage={ITEMS_PER_PAGE}
            onPageSizeChange={(newSize) => {
              setLocalPageSize(newSize);
              setCurrentPage(1); // 重置到第一页
            }}
            pageSizeOptions={[10, 20, 50, 100]}
          />
        </div>
      )}

      <AccountDetailsDialog
        account={accounts.find(a => a.id === detailsAccount?.id) || null}
        onClose={() => setDetailsAccount(null)}
        onUpdatePriority={updateAccountPriority}
        onUpdateModelAccess={updateAccountModelAccess}
        onUpdateProjectId={updateAccountProjectId}
        onAutoFetchProjectId={autoFetchAccountProjectId}
      />
      <DeviceFingerprintDialog
        account={deviceAccount}
        onClose={() => setDeviceAccount(null)}
      />

      <ModalDialog
        isOpen={!!deleteConfirmId || isBatchDelete}
        title={
          isBatchDelete
            ? t("accounts.dialog.batch_delete_title")
            : t("accounts.dialog.delete_title")
        }
        message={
          isBatchDelete
            ? t("accounts.dialog.batch_delete_msg", { count: selectedIds.size })
            : t("accounts.dialog.delete_msg")
        }
        type="confirm"
        confirmText={t("common.delete")}
        isDestructive={true}
        onConfirm={isBatchDelete ? executeBatchDelete : executeDelete}
        onCancel={() => {
          setDeleteConfirmId(null);
          setIsBatchDelete(false);
        }}
      />

      <ModalDialog
        isOpen={isRefreshConfirmOpen}
        title={
          selectedIds.size > 0
            ? t("accounts.dialog.batch_refresh_title")
            : t("accounts.dialog.refresh_title")
        }
        message={
          selectedIds.size > 0
            ? t("accounts.dialog.batch_refresh_msg", {
              count: selectedIds.size,
            })
            : t("accounts.dialog.refresh_msg")
        }
        type="confirm"
        confirmText={t("common.refresh")}
        isDestructive={false}
        onConfirm={executeRefresh}
        onCancel={() => setIsRefreshConfirmOpen(false)}
      />



      <ModalDialog
        isOpen={isWarmupConfirmOpen}
        title={
          warmupTargetAccountId
            ? t("accounts.dialog.single_warmup_title", "账号手动预热")
            : selectedIds.size > 0
              ? t("accounts.dialog.batch_warmup_title", "批量手动预热")
              : t("accounts.dialog.warmup_all_title", "全量手动预热")
        }
        message={
          warmupTargetAccountId
            ? t(
              "accounts.dialog.single_warmup_msg",
              "确定要为该账号触发预热吗？使用预热功能将通过反向代理发起一次小额 Token 的请求以激活会话与周期。",
            )
            : selectedIds.size > 0
              ? t(
                "accounts.dialog.batch_warmup_msg",
                "确定要为选中的 {{count}} 个账号立即触发预热吗？使用预热功能将通过反向代理发起小额 Token 的请求以激活周期。",
                { count: selectedIds.size },
              )
              : t(
                "accounts.dialog.warmup_all_msg",
                "确定要立即为所有符合条件的账号触发预热任务吗？使用预热功能将通过反向代理发起小额 Token 的请求以激活周期。",
              )
        }
        type="confirm"
        confirmText={t("accounts.warmup_now", "立即预热")}
        isDestructive={false}
        onConfirm={async () => {
          setIsWarmupConfirmOpen(false);
          if (warmupTargetAccountId) {
            const targetId = warmupTargetAccountId;
            setWarmupTargetAccountId(null);
            await executeSingleWarmup(targetId);
          } else {
            await handleWarmupAll();
          }
        }}
        onCancel={() => {
          setIsWarmupConfirmOpen(false);
          setWarmupTargetAccountId(null);
        }}
      />

      {/* 账号错误详情弹窗 */}
      <AccountErrorDialog
        account={accounts.find(a => a.id === errorAccountId) || null}
        onClose={() => setErrorAccountId(null)}
      />

      {/* [NEW #3726] 批量导入流式进度模态展示 */}
      {importProgress && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50 backdrop-blur-sm p-4">
          <div className="w-full max-w-md rounded-2xl bg-base-100 p-6 shadow-2xl border border-base-200 dark:border-base-700 animate-in fade-in zoom-in-95 duration-200">
            <h3 className="text-lg font-bold text-base-content flex items-center gap-2">
              <Sparkles className="w-5 h-5 text-primary animate-spin" />
              {t("accounts.add.batch_progress", "正在高速导入账号...")}
            </h3>
            <div className="mt-4 space-y-2">
              <div className="flex justify-between text-xs text-base-content/70">
                <span>{importProgress.current_email || t("common.processing", "处理中...")}</span>
                <span className="font-mono font-semibold">
                  {importProgress.current} / {importProgress.total}
                </span>
              </div>
              <div className="w-full bg-base-200 rounded-full h-2.5 overflow-hidden">
                <div
                  className="bg-primary h-2.5 rounded-full transition-all duration-300"
                  style={{
                    width: `${Math.round((importProgress.current / Math.max(importProgress.total, 1)) * 100)}%`,
                  }}
                />
              </div>
              <div className="flex justify-between text-xs text-base-content/60 pt-1 font-mono">
                <span className="text-success">
                  {t("common.success", "成功")}: {importProgress.success}
                </span>
                {importProgress.failed > 0 && (
                  <span className="text-error">
                    {t("common.failed", "失败")}: {importProgress.failed}
                  </span>
                )}
              </div>
            </div>
          </div>
        </div>
      )}
      </motion.div>
    </div>
  );
}

export default Accounts;
