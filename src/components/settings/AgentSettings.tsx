import React, { useState } from "react";
import { useTranslation } from "react-i18next";
import { Save, Check, Bot, Laptop, ShieldCheck, Zap, HelpCircle, BookOpen, Sparkles, ChevronDown, ChevronUp } from "lucide-react";
import { ExperimentalConfig } from "../../types/config";
import { showToast } from "../common/ToastContainer";
import ModalDialog from "../common/ModalDialog";

interface AgentSettingsProps {
    experimentalConfig?: ExperimentalConfig;
    onChange: (updates: Partial<ExperimentalConfig>) => void;
    onSave?: () => Promise<void> | void;
}

export const AgentSettings: React.FC<AgentSettingsProps> = ({
    experimentalConfig,
    onChange,
    onSave,
}) => {
    const { t } = useTranslation();
    const [isSaving, setIsSaving] = useState(false);
    const [savedSuccessfully, setSavedSuccessfully] = useState(false);

    const isEnabled = experimentalConfig?.enable_cowork_auto_compact ?? false;
    const threshold = experimentalConfig?.cowork_compact_threshold ?? 200000;
    const isManualCompactEnabled = experimentalConfig?.enable_cowork_manual_compact ?? false;

    // 开启实验性深度归档时的两步确认弹窗状态
    const [isRiskModalOpen, setIsRiskModalOpen] = useState(false);
    const [isGuideModalOpen, setIsGuideModalOpen] = useState(false);

    const handleManualCompactToggle = (checked: boolean) => {
        if (checked) {
            setIsRiskModalOpen(true);
        } else {
            onChange({ enable_cowork_manual_compact: false });
        }
    };

    const handleRiskModalConfirm = () => {
        setIsRiskModalOpen(false);
        setIsGuideModalOpen(true);
    };

    const handleGuideModalConfirm = () => {
        setIsGuideModalOpen(false);
        onChange({ enable_cowork_manual_compact: true });
        showToast(t("proxy.agent_settings.claude_desktop.toast_manual_enabled", { defaultValue: "已成功启用 ./compact 深度归档增强" }), "success");
    };

    const [showGuide, setShowGuide] = useState(false);

    const handleSave = async () => {
        setIsSaving(true);
        try {
            if (onSave) {
                await onSave();
            }
            setSavedSuccessfully(true);
            showToast(t("common.success", { defaultValue: "特定 Agent 设置已保存" }), "success");
            setTimeout(() => setSavedSuccessfully(false), 2000);
        } catch (error: any) {
            console.error("保存特定 Agent 设置失败:", error);
            showToast(t("common.error", { defaultValue: "保存失败" }), "error");
        } finally {
            setIsSaving(false);
        }
    };

    return (
        <div className="space-y-5 text-gray-800 dark:text-gray-200">
            {/* 顶栏说明提示 */}
            <div className="p-3.5 bg-blue-50/70 dark:bg-blue-950/20 rounded-xl border border-blue-200/70 dark:border-blue-800/40 text-xs leading-relaxed space-y-1">
                <div className="font-semibold text-blue-900 dark:text-blue-300 flex items-center gap-1.5">
                    <Bot size={14} className="text-blue-600 dark:text-blue-400" />
                    {t("proxy.agent_settings.banner_title", { defaultValue: "特定 Agent 专属特性与优化治理" })}
                </div>
                <p className="text-gray-600 dark:text-gray-400">
                    {t("proxy.agent_settings.banner_desc", {
                        defaultValue: "针对主流智能体（Claude Desktop、Claude Code、Cursor、Cline 等）的客户端特异性机制与沙箱限制，提供非侵入式的网关级调度协同。默认保持纯净线缆，仅在启用后对指定 Agent 流量精准介入。"
                    })}
                </p>
            </div>

            {/* 板块 1: Claude Desktop 板块 */}
            <div className="p-4 bg-gray-50/70 dark:bg-base-200/60 rounded-xl border border-gray-200/70 dark:border-base-300 space-y-4">
                {/* 标题栏 */}
                <div className="flex items-center justify-between pb-3 border-b border-gray-200/60 dark:border-base-300/60">
                    <div className="flex items-center gap-2">
                        <Laptop size={16} className="text-cyan-500" />
                        <span className="text-sm font-bold text-gray-900 dark:text-white">
                            {t("proxy.agent_settings.claude_desktop.title", { defaultValue: "Claude Desktop 系列" })}
                        </span>
                        <span className="text-[10px] px-2 py-0.5 rounded-full font-medium bg-cyan-100 dark:bg-cyan-900/40 text-cyan-700 dark:text-cyan-300">
                            {t("proxy.agent_settings.claude_desktop.tag", { defaultValue: "Cowork 模式专属" })}
                        </span>
                    </div>
                </div>

                {/* Cowork 模式自动响应式自愈压缩开关 */}
                <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3 pb-3 border-b border-gray-200/60 dark:border-base-300/60">
                    <div className="space-y-0.5 max-w-xl">
                        <div className="text-xs font-semibold text-gray-900 dark:text-white flex items-center gap-1.5">
                            <Zap size={14} className="text-amber-500" />
                            {t("proxy.agent_settings.claude_desktop.auto_compact_title", {
                                defaultValue: "Cowork 模式自动响应式压缩自愈 (Auto Reactive Compact)"
                            })}
                        </div>
                        <p className="text-[11px] text-gray-500 dark:text-gray-400 leading-normal">
                            {t("proxy.agent_settings.claude_desktop.auto_compact_desc", {
                                defaultValue: "针对 Cowork 模式无法敲击 /compact 且沙箱旁路本地配置、高频全屏截屏导致上下文迅速膨胀至 200k+（单次 JSON 达 20~36MB）引发几十秒卡顿的顽疾。开启后，网关在后台实行双重确权校验（严格识别 Cowork 会话并对压缩总结请求无条件豁免放行），就地触发客户端内置 Summarizer 自动打上 compact_boundary 折叠历史与截图，恢复秒级极速响应。默认关闭以完整享受 Gemini 100万 Token 超长上下文。"
                            })}
                        </p>
                    </div>
                    <label className="relative inline-flex items-center cursor-pointer select-none shrink-0">
                        <input
                            type="checkbox"
                            checked={isEnabled}
                            onChange={(e) => onChange({ enable_cowork_auto_compact: e.target.checked })}
                            className="sr-only peer"
                        />
                        <div className="w-11 h-6 bg-gray-200 peer-focus:outline-hidden rounded-full peer dark:bg-gray-700 peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-cyan-600"></div>
                    </label>
                </div>

                {/* 阈值编辑区 (仅开启时可用) */}
                <div className={`space-y-3 transition-all duration-200 ${isEnabled ? "opacity-100" : "opacity-50 pointer-events-none"}`}>
                    <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-2">
                        <div className="space-y-0.5">
                            <label className="text-xs font-semibold text-gray-800 dark:text-gray-200">
                                {t("proxy.agent_settings.claude_desktop.threshold_label", {
                                    defaultValue: "压缩触发门限 (Tokens)"
                                })}
                            </label>
                            <p className="text-[11px] text-gray-500 dark:text-gray-400">
                                {t("proxy.agent_settings.claude_desktop.threshold_desc", {
                                    defaultValue: "当 Cowork 会话预估 Token 水位达到此数值时触发自愈信号。全屏截图按官方规格精准折算（~1600 tokens/张）。"
                                })}
                            </p>
                        </div>
                        <div className="flex items-center gap-2">
                            <input
                                type="number"
                                min={50000}
                                max={500000}
                                step={10000}
                                value={threshold}
                                onChange={(e) => {
                                    const val = parseInt(e.target.value, 10);
                                    if (!isNaN(val)) {
                                        onChange({ cowork_compact_threshold: Math.max(50000, val) });
                                    }
                                }}
                                className="w-32 px-3 py-1.5 text-xs text-right font-mono bg-white dark:bg-base-100 border border-gray-300 dark:border-base-300 rounded-lg focus:outline-hidden focus:ring-1 focus:ring-cyan-500"
                            />
                            <span className="text-xs text-gray-500 dark:text-gray-400">Tokens</span>
                        </div>
                    </div>

                    {/* 快捷推荐预设胶囊 */}
                    <div className="flex flex-wrap items-center gap-1.5 pt-1">
                        <span className="text-[11px] text-gray-400 dark:text-gray-500 mr-1">
                            {t("proxy.agent_settings.claude_desktop.presets_label", { defaultValue: "快捷预设:" })}
                        </span>
                        {[
                            { label: t("proxy.agent_settings.claude_desktop.preset_fast", { defaultValue: "150,000 (极速)" }), val: 150000 },
                            { label: t("proxy.agent_settings.claude_desktop.preset_agile", { defaultValue: "180,000 (敏捷)" }), val: 180000 },
                            { label: t("proxy.agent_settings.claude_desktop.preset_recommended", { defaultValue: "200,000 (官方推荐)" }), val: 200000 },
                            { label: t("proxy.agent_settings.claude_desktop.preset_relaxed", { defaultValue: "250,000 (宽裕)" }), val: 250000 },
                        ].map((preset) => (
                            <button
                                key={preset.val}
                                type="button"
                                onClick={() => onChange({ cowork_compact_threshold: preset.val })}
                                className={`text-[11px] px-2.5 py-1 rounded-md font-medium transition-all ${
                                    threshold === preset.val
                                        ? "bg-cyan-500 text-white shadow-xs"
                                        : "bg-white dark:bg-base-100 text-gray-600 dark:text-gray-400 border border-gray-200 dark:border-base-300 hover:border-cyan-300 dark:hover:border-cyan-700"
                                }`}
                            >
                                {preset.label}
                            </button>
                        ))}
                    </div>

                    {/* 双重校验安全保障提示 */}
                    <div className="flex items-start gap-2 p-2.5 bg-amber-50/60 dark:bg-amber-950/20 rounded-lg border border-amber-200/60 dark:border-amber-800/30 text-[11px] text-amber-800 dark:text-amber-300">
                        <ShieldCheck size={14} className="shrink-0 mt-0.5 text-amber-600 dark:text-amber-400" />
                        <span>
                            {t("proxy.agent_settings.claude_desktop.safety_note", {
                                defaultValue: "后台双重安全校验：① 仅对 tools 显式包含 mcp__cowork 的桌面会话生效，普通 CLI / Cursor 绝对零误伤；② 对携带 x-stainless-helper: compaction 或 Prompt 包含官方压缩签名的总结请求无条件放行，绝对杜绝卡死会话。"
                            })}
                        </span>
                    </div>
                </div>

                {/* ===== 实验性功能：Claude Cowork 会话长寿命压缩治理套件 ===== */}
                <div className="pt-4 border-t border-purple-200/60 dark:border-purple-900/30 space-y-3.5">
                    {/* 头部标题与教学入口 */}
                    <div className="flex flex-col sm:flex-row sm:items-start justify-between gap-3">
                        <div className="space-y-1 max-w-xl">
                            <div className="flex items-center gap-1.5 font-semibold text-xs text-purple-900 dark:text-purple-300">
                                <Sparkles size={14} className="text-purple-600 dark:text-purple-400 shrink-0" />
                                <span>{t("proxy.agent_settings.claude_desktop.deep_compact_title", { defaultValue: "Claude Cowork 深度归档增强 (Deep Compact)" })}</span>
                                <span className="text-[10px] px-1.5 py-0.5 rounded bg-purple-100 dark:bg-purple-950/70 text-purple-700 dark:text-purple-300 border border-purple-300/80 dark:border-purple-800/60 font-medium">
                                    {t("proxy.agent_settings.claude_desktop.experimental_tag", { defaultValue: "实验性功能" })}
                                </span>
                            </div>
                            <p className="text-[11px] text-gray-500 dark:text-gray-400 leading-normal">
                                {t("proxy.agent_settings.claude_desktop.deep_compact_desc", {
                                    defaultValue: "针对 Claude Cowork 模式无法通过 /compact 进行深度归档（被桌面拦截为未知技能且官方强制保留 50% 历史）的底层缺陷。开启后支持在会话中发送 ./compact 穿透触发深度归档，并可配合下方微创补丁注入 8k 深度归档活跃上下文硬预算。后台已与上方自动压缩无缝互锁，绝不撞车。"
                                })}
                            </p>
                        </div>
                        <button
                            type="button"
                            onClick={() => setShowGuide(!showGuide)}
                            className="btn btn-xs bg-purple-50 hover:bg-purple-100 dark:bg-purple-950/40 dark:hover:bg-purple-900/50 text-purple-700 dark:text-purple-300 border border-purple-200 dark:border-purple-800 text-[11px] gap-1 shrink-0 mt-0.5"
                        >
                            <BookOpen size={12} />
                            <span>{showGuide ? t("proxy.agent_settings.claude_desktop.guide_toggle_close", { defaultValue: "收起使用教程" }) : t("proxy.agent_settings.claude_desktop.guide_toggle_open", { defaultValue: "使用教程与原理解析" })}</span>
                            {showGuide ? <ChevronUp size={12} /> : <ChevronDown size={12} />}
                        </button>
                    </div>

                    {/* 可折叠使用教程与原理解析卡片 */}
                    {showGuide && (
                        <div className="p-3.5 bg-gradient-to-br from-purple-50/70 to-indigo-50/40 dark:from-purple-950/30 dark:to-base-200/50 rounded-lg border border-purple-200/70 dark:border-purple-800/40 text-[11px] space-y-2 animate-fadeIn">
                            <div className="font-semibold text-purple-900 dark:text-purple-200 flex items-center gap-1.5">
                                <HelpCircle size={13} className="text-purple-600 dark:text-purple-400" />
                                <span>{t("proxy.agent_settings.claude_desktop.guide_title", { defaultValue: "为什么需要打【./compact】？核心机制与操作指南" })}</span>
                            </div>
                            <ol className="list-decimal list-inside space-y-1.5 text-gray-600 dark:text-gray-300 leading-relaxed pl-1">
                                <li>
                                    <strong>{t("proxy.agent_settings.claude_desktop.guide_item_1_title", { defaultValue: "为什么不是 /compact？" })}</strong>{" "}
                                    {t("proxy.agent_settings.claude_desktop.guide_item_1_desc", { defaultValue: "Claude Desktop 前端缺少命令解析器，直接敲 /compact 会被前端误包装为未知 Skill 拦截报错；而在前面加上小圆点输入 ./compact，前端会将其判定为普通聊天文本放行至网关。" })}
                                </li>
                                <li>
                                    <strong>{t("proxy.agent_settings.claude_desktop.guide_item_2_title", { defaultValue: "网关如何智能捕获与协同？" })}</strong>{" "}
                                    {t("proxy.agent_settings.claude_desktop.guide_item_2_desc", { defaultValue: "8045 网关在捕获到 ./compact 时，就地向客户端协调回送微创自愈假信号，激活客户端内置的 Summarizer 进行历史深度折叠，并在完成后优雅回显真实节省的 Token 量（如 Compacted conversation · saved 52k tokens）。" })}
                                </li>
                                <li>
                                    <strong>{t("proxy.agent_settings.claude_desktop.guide_item_3_title", { defaultValue: "视觉界面保留 vs 底层物理轻量化：" })}</strong>{" "}
                                    {t("proxy.agent_settings.claude_desktop.guide_item_3_desc", { defaultValue: "压缩后，您在桌面 UI 聊天记录中依然能完整向上滚动查看所有历史讨论（对视觉零破坏）；但在底层发送给大模型处理时，前面的数百轮历史已被 100% 浓缩为轻量级摘要，彻底释放 80%~90% 的上下文包袱，恢复秒级响应！" })}
                                </li>
                                <li>
                                    <strong>{t("proxy.agent_settings.claude_desktop.guide_item_4_title", { defaultValue: "自动压缩与手动深度归档的智能互锁：" })}</strong>{" "}
                                    {t("proxy.agent_settings.claude_desktop.guide_item_4_desc", { defaultValue: "两者同时开启时，网关在手动 ./compact 期间会自动压制自动压缩门限，两者无缝共生、智能互锁，彻底杜绝双重 400 撞车！" })}
                                </li>
                            </ol>
                        </div>
                    )}

                    {/* 开关：启用 ./compact 对话框手动深度归档 */}
                    <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3 p-3 bg-white dark:bg-base-100 rounded-lg border border-gray-200/80 dark:border-base-300">
                        <div className="space-y-0.5">
                            <div className="text-xs font-semibold text-gray-900 dark:text-white flex items-center gap-1.5">
                                <Zap size={13} className="text-purple-600 dark:text-purple-400" />
                                <span>{t("proxy.agent_settings.claude_desktop.manual_compact_title", { defaultValue: "启用 ./compact 对话框指令穿透" })}</span>
                            </div>
                            <p className="text-[11px] text-gray-500 dark:text-gray-400">
                                {t("proxy.agent_settings.claude_desktop.manual_compact_desc", {
                                    defaultValue: "开启后，在 Cowork 任意会话对话框中直接发送 ./compact 即可随时按需触发全量历史折叠压缩。默认关闭。"
                                })}
                            </p>
                        </div>
                        <label className="relative inline-flex items-center cursor-pointer select-none shrink-0">
                            <input
                                type="checkbox"
                                checked={isManualCompactEnabled}
                                onChange={(e) => handleManualCompactToggle(e.target.checked)}
                                className="sr-only peer"
                            />
                            <div className="w-11 h-6 bg-gray-200 peer-focus:outline-hidden rounded-full peer dark:bg-gray-700 peer-checked:after:translate-x-full peer-checked:after:border-white after:content-[''] after:absolute after:top-[2px] after:left-[2px] after:bg-white after:border-gray-300 after:border after:rounded-full after:h-5 after:w-5 after:transition-all dark:border-gray-600 peer-checked:bg-purple-600"></div>
                        </label>
                    </div>
                </div>
            </div>

            {/* 保存按钮 */}
            {onSave && (
                <div className="flex justify-end pt-2">
                    <button
                        onClick={handleSave}
                        disabled={isSaving}
                        className={`btn btn-sm text-xs gap-1.5 font-medium transition-all ${
                            savedSuccessfully
                                ? "bg-green-600 hover:bg-green-700 text-white"
                                : "bg-cyan-600 hover:bg-cyan-700 text-white shadow-xs"
                        }`}
                    >
                        {savedSuccessfully ? (
                            <>
                                <Check size={14} />
                                {t("common.saved", { defaultValue: "已保存" })}
                            </>
                        ) : (
                            <>
                                <Save size={14} />
                                {isSaving ? t("common.saving", { defaultValue: "保存中..." }) : t("common.save", { defaultValue: "保存设置" })}
                            </>
                        )}
                    </button>
                </div>
            )}
            {/* 弹窗 1: 启用说明与安全边界 (极简清晰版) */}
            <ModalDialog
                isOpen={isRiskModalOpen}
                title={t("proxy.agent_settings.modals.risk_title", { defaultValue: "启用 Cowork 压缩增强 (实验性)" })}
                type="info"
                confirmText={t("proxy.agent_settings.modals.risk_confirm", { defaultValue: "下一步：查看用法" })}
                cancelText={t("common.cancel", { defaultValue: "取消" })}
                onConfirm={handleRiskModalConfirm}
                onCancel={() => setIsRiskModalOpen(false)}
            >
                <div className="space-y-2.5 text-xs text-gray-600 dark:text-gray-300">
                    <div className="p-2.5 bg-blue-50/70 dark:bg-blue-950/30 rounded-lg border border-blue-200/60 dark:border-blue-800/40 space-y-1">
                        <div className="font-semibold text-blue-900 dark:text-blue-200 flex items-center gap-1.5">
                            <span>{t("proxy.agent_settings.modals.risk_opt1_title", { defaultValue: "✨ 只开开关（完全零风险、零侵入）" })}</span>
                        </div>
                        <div className="text-[11px] text-blue-800/80 dark:text-blue-300/80 leading-relaxed">
                            {t("proxy.agent_settings.modals.risk_opt1_desc", { defaultValue: "不修改任何本地软件。开启后即可在会话中敲 ./compact 触发官方原生折半压缩（安全释放 ~40% 上下文）。" })}
                        </div>
                    </div>

                    <div className="p-2.5 bg-purple-50/70 dark:bg-purple-950/30 rounded-lg border border-purple-200/60 dark:border-purple-800/40 space-y-1">
                        <div className="font-semibold text-purple-900 dark:text-purple-200 flex items-center gap-1.5">
                            <span>{t("proxy.agent_settings.modals.risk_opt2_title", { defaultValue: "⚡ 配合补丁（可选，极限深度瘦身）" })}</span>
                        </div>
                        <div className="text-[11px] text-purple-800/80 dark:text-purple-300/80 leading-relaxed">
                            {t("proxy.agent_settings.modals.risk_opt2_desc", { defaultValue: "若后续点击注入下方微创补丁，将破除官方 50% 历史残留限制，把上下文活跃消息直接削减到 8k 以下（释放 85%+）。系统自动隔离备份，随时一键还原。" })}
                        </div>
                    </div>
                </div>
            </ModalDialog>

            {/* 弹窗 2: ./compact 极简教学指南 */}
            <ModalDialog
                isOpen={isGuideModalOpen}
                title={t("proxy.agent_settings.modals.guide_title", { defaultValue: "使用教学：如何触发压缩" })}
                type="success"
                confirmText={t("proxy.agent_settings.modals.guide_confirm", { defaultValue: "我已掌握，立即开启" })}
                cancelText={t("common.back", { defaultValue: "返回" })}
                onConfirm={handleGuideModalConfirm}
                onCancel={() => setIsGuideModalOpen(false)}
            >
                <div className="space-y-3 text-xs text-gray-600 dark:text-gray-300">
                    <p className="text-gray-700 dark:text-gray-200">
                        {t("proxy.agent_settings.modals.guide_instruction", { defaultValue: "在 Claude Cowork 任意对话框中直接发送：" })}
                    </p>
                    <div className="flex items-center justify-between p-2.5 bg-purple-100/70 dark:bg-purple-950/50 rounded-lg border border-purple-300/70 dark:border-purple-700 font-mono text-sm text-purple-900 dark:text-purple-200 font-bold">
                        <span>./compact</span>
                        <span className="text-[11px] font-normal text-purple-600 dark:text-purple-300">
                            {t("proxy.agent_settings.modals.guide_dot_note", { defaultValue: "（必须带小圆点）" })}
                        </span>
                    </div>
                    <div className="text-[11px] text-gray-500 dark:text-gray-400 space-y-1 leading-relaxed">
                        <p>{t("proxy.agent_settings.modals.guide_bullet_1", { defaultValue: "• 为什么带点：因为直接打 /compact 会被桌面拦截，带点可穿透网关。" })}</p>
                        <p>{t("proxy.agent_settings.modals.guide_bullet_2", { defaultValue: "• 聊天记录不丢：UI 界面历史完整可见，底层自动减负恢复极速响应。" })}</p>
                    </div>
                </div>
            </ModalDialog>
        </div>
    );
};

export default AgentSettings;
