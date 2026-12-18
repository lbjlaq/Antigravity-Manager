import { Gemini, Claude, OpenAI } from '@lobehub/icons';

/**
 * 模型配置接口
 */
export interface ModelConfig {
    /** 模型完整显示名称 (作为回退或默认展示) */
    label: string;
    /** 模型简短标签 (用于列表/卡片) */
    shortLabel: string;
    /** 保护模型的键名 */
    protectedKey: string;
    /** 模型图标组件 */
    Icon: React.ComponentType<any>;
    /** 国际化键名 (用于动态名称) */
    i18nKey: string;
    /** 描述信息键名 (用于详细说明) */
    i18nDescKey: string;
    /** 所属系列/分组 */
    group: string;
    /** 选填标签 (用于筛选) */
    tags?: string[];
}

/**
 * 模型配置映射
 * 键为模型 ID，值为模型配置
 */
export const MODEL_CONFIG: Record<string, ModelConfig> = {
    // Gemini 3.x 系列
    'gemini-3.8-flash': {
        label: 'Gemini 3.8 Flash',
        shortLabel: 'G3.8 Flash',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 3',
        tags: ['flash'],
    },
    'gemini-3.8-flash-tiered': {
        label: 'Gemini 3.8 Flash',
        shortLabel: 'G3.8 Flash',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 3',
        tags: ['flash', 'tiered'],
    },
    'gemini-3.8-flash-high': {
        label: 'Gemini 3.8 Flash (High)',
        shortLabel: 'G3.8 High',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 3',
        tags: ['flash', 'high'],
    },
    'gemini-3.8-flash-medium': {
        label: 'Gemini 3.8 Flash (Medium)',
        shortLabel: 'G3.8 Med',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 3',
        tags: ['flash', 'medium'],
    },
    'gemini-3.8-flash-low': {
        label: 'Gemini 3.8 Flash (Low)',
        shortLabel: 'G3.8 Low',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 3',
        tags: ['flash', 'low'],
    },
    // Gemini 4 系列 (Neon / Carbon / Argon / Hydrogen 官方新一代模型)
    'gemini-4-neon': {
        label: 'Gemini 4 Neon',
        shortLabel: 'G4 Neon',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'neon'],
    },
    'gemini-4-neon-xhigh': {
        label: 'Gemini 4 Neon (XHigh)',
        shortLabel: 'G4 Neon XHigh',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'neon', 'xhigh'],
    },
    'gemini-4-neon-high': {
        label: 'Gemini 4 Neon (High)',
        shortLabel: 'G4 Neon High',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'neon', 'high'],
    },
    'gemini-4-neon-medium': {
        label: 'Gemini 4 Neon (Medium)',
        shortLabel: 'G4 Neon Med',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'neon', 'medium'],
    },
    'gemini-4-neon-low': {
        label: 'Gemini 4 Neon (Low)',
        shortLabel: 'G4 Neon Low',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'neon', 'low'],
    },
    'gemini-4-carbon': {
        label: 'Gemini 4 Carbon',
        shortLabel: 'G4 Carbon',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'carbon'],
    },
    'gemini-4-carbon-xhigh': {
        label: 'Gemini 4 Carbon (XHigh)',
        shortLabel: 'G4 Carbon XHigh',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'carbon', 'xhigh'],
    },
    'gemini-4-carbon-high': {
        label: 'Gemini 4 Carbon (High)',
        shortLabel: 'G4 Carbon High',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'carbon', 'high'],
    },
    'gemini-4-carbon-medium': {
        label: 'Gemini 4 Carbon (Medium)',
        shortLabel: 'G4 Carbon Med',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'carbon', 'medium'],
    },
    'gemini-4-carbon-low': {
        label: 'Gemini 4 Carbon (Low)',
        shortLabel: 'G4 Carbon Low',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'carbon', 'low'],
    },
    'gemini-4-argon': {
        label: 'Gemini 4 Argon',
        shortLabel: 'G4 Argon',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'argon'],
    },
    'gemini-4-argon-xhigh': {
        label: 'Gemini 4 Argon (XHigh)',
        shortLabel: 'G4 Argon XHigh',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'argon', 'xhigh'],
    },
    'gemini-4-argon-high': {
        label: 'Gemini 4 Argon (High)',
        shortLabel: 'G4 High',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'argon', 'high'],
    },
    'gemini-4-argon-medium': {
        label: 'Gemini 4 Argon (Medium)',
        shortLabel: 'G4 Med',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'argon', 'medium'],
    },
    'gemini-4-argon-low': {
        label: 'Gemini 4 Argon (Low)',
        shortLabel: 'G4 Low',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'argon', 'low'],
    },
    'gemini-pro-orchestrator-neon': {
        label: 'Orchestrator (Neon)',
        shortLabel: 'Orch Neon',
        protectedKey: 'gemini-4-neon',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro',
        i18nDescKey: 'proxy.model.pro',
        group: 'Gemini 4',
        tags: ['pro', 'neon', 'orchestrator'],
    },
    'gemini-pro-orchestrator': {
        label: 'Orchestrator (Carbon)',
        shortLabel: 'Orch Carbon',
        protectedKey: 'gemini-4-carbon',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro',
        i18nDescKey: 'proxy.model.pro',
        group: 'Gemini 4',
        tags: ['pro', 'carbon', 'orchestrator'],
    },
    'gemini-pro-orchestrator-argon': {
        label: 'Orchestrator (Argon)',
        shortLabel: 'Orch Argon',
        protectedKey: 'gemini-4-argon',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro',
        i18nDescKey: 'proxy.model.pro',
        group: 'Gemini 4',
        tags: ['pro', 'argon', 'orchestrator'],
    },
    'gemini-pro-orchestrator-g1-pro': {
        label: 'Orchestrator (Argon)',
        shortLabel: 'Orchestrator',
        protectedKey: 'gemini-4-argon',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro',
        i18nDescKey: 'proxy.model.pro',
        group: 'Gemini 4',
        tags: ['pro', 'argon', 'orchestrator'],
    },
    'gemini-4-hydrogen': {
        label: 'Gemini 4 Hydrogen',
        shortLabel: 'G4 Hydrogen',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen'],
    },
    'gemini-4-hydrogen-xhigh': {
        label: 'Gemini 4 Hydrogen (XHigh)',
        shortLabel: 'G4 Hydrogen XHigh',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'xhigh'],
    },
    'gemini-4-hydrogen-high': {
        label: 'Gemini 4 Hydrogen (High)',
        shortLabel: 'G4 Hydrogen High',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'high'],
    },
    'gemini-4-hydrogen-medium': {
        label: 'Gemini 4 Hydrogen (Medium)',
        shortLabel: 'G4 Hydrogen Med',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'medium'],
    },
    'gemini-4-hydrogen-low': {
        label: 'Gemini 4 Hydrogen (Low)',
        shortLabel: 'G4 Hydrogen Low',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'low'],
    },
    'gemini-4-hydrogen-tiered-xhigh': {
        label: 'Gemini 4 Hydrogen (Tiered XHigh)',
        shortLabel: 'G4 Hy Tiered XH',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'tiered', 'xhigh'],
    },
    'gemini-4-hydrogen-tiered-high': {
        label: 'Gemini 4 Hydrogen (Tiered High)',
        shortLabel: 'G4 Hy Tiered H',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'tiered', 'high'],
    },
    'gemini-4-hydrogen-sonar': {
        label: 'Gemini 4 Hydrogen (Sonar)',
        shortLabel: 'G4 Hy Sonar',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_preview',
        i18nDescKey: 'proxy.model.flash_preview',
        group: 'Gemini 4',
        tags: ['flash', 'hydrogen', 'sonar'],
    },


    // Gemini 3.1 Pro & 图像
    'gemini-3.1-pro': {
        label: 'Gemini 3.1 Pro',
        shortLabel: 'G3.1 Pro',
        protectedKey: 'gemini-pro',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro',
        i18nDescKey: 'proxy.model.pro',
        group: 'Gemini 3',
        tags: ['pro'],
    },
    'gemini-3.1-pro-high': {
        label: 'Gemini 3.1 Pro High',
        shortLabel: 'G3.1 Pro',
        protectedKey: 'gemini-pro',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro_high',
        i18nDescKey: 'proxy.model.pro_high',
        group: 'Gemini 3',
        tags: ['pro', 'high'],
    },
    'gemini-3.1-pro-low': {
        label: 'Gemini 3.1 Pro Low',
        shortLabel: 'G3.1 Low',
        protectedKey: 'gemini-pro',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro_low',
        i18nDescKey: 'proxy.model.pro_low',
        group: 'Gemini 3',
        tags: ['pro', 'low'],
    },
    'gemini-3.5-flash-lite': {
        label: 'Gemini 3.5 Flash Lite',
        shortLabel: 'G3.5 Lite',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_lite',
        i18nDescKey: 'proxy.model.flash_lite',
        group: 'Gemini 3',
        tags: ['flash', 'lite'],
    },
    'gemini-3.1-flash-lite': {
        label: 'Gemini 3.1 Flash Lite',
        shortLabel: 'G3.1 Lite',
        protectedKey: 'gemini-flash',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.flash_lite',
        i18nDescKey: 'proxy.model.flash_lite',
        group: 'Gemini 3',
        tags: ['flash', 'lite'],
    },
    'gemini-3.1-flash-image': {
        label: 'Gemini 3.1 Flash Image',
        shortLabel: 'G3.1 Image',
        protectedKey: 'gemini-3.1-flash-image',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro_image',
        i18nDescKey: 'proxy.model.pro_image_1_1',
        group: 'Gemini 3',
        tags: ['image', 'flash'],
    },
    'gemini-3-pro-image': {
        label: 'Gemini 3 Image',
        shortLabel: 'G3 Image',
        protectedKey: 'gemini-3-pro-image',
        Icon: Gemini.Color,
        i18nKey: 'proxy.model.pro_image',
        i18nDescKey: 'proxy.model.pro_image_1_1',
        group: 'Gemini 3',
        tags: ['image'],
    },

    // Claude 5.5 系列
    'claude-opus-5-5': {
        label: 'Claude Opus 5.5',
        shortLabel: 'Opus 5.5',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus',
        i18nDescKey: 'proxy.model.claude_opus',
        group: 'Claude',
        tags: ['opus', '5.5'],
    },
    'claude-opus-5-5-high': {
        label: 'Claude Opus 5.5 (High)',
        shortLabel: 'Opus 5.5 High',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus',
        i18nDescKey: 'proxy.model.claude_opus',
        group: 'Claude',
        tags: ['opus', '5.5', 'high'],
    },
    'claude-opus-5-5-medium': {
        label: 'Claude Opus 5.5 (Medium)',
        shortLabel: 'Opus 5.5 Med',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus',
        i18nDescKey: 'proxy.model.claude_opus',
        group: 'Claude',
        tags: ['opus', '5.5', 'medium'],
    },
    'claude-opus-5-5-low': {
        label: 'Claude Opus 5.5 (Low)',
        shortLabel: 'Opus 5.5 Low',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus',
        i18nDescKey: 'proxy.model.claude_opus',
        group: 'Claude',
        tags: ['opus', '5.5', 'low'],
    },
    'claude-sonnet-5-5': {
        label: 'Claude Sonnet 5.5',
        shortLabel: 'Sonnet 5.5',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_sonnet',
        i18nDescKey: 'proxy.model.claude_sonnet',
        group: 'Claude',
        tags: ['sonnet', '5.5'],
    },
    'claude-sonnet-5-5-high': {
        label: 'Claude Sonnet 5.5 (High)',
        shortLabel: 'Sonnet 5.5 High',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_sonnet',
        i18nDescKey: 'proxy.model.claude_sonnet',
        group: 'Claude',
        tags: ['sonnet', '5.5', 'high'],
    },
    'claude-sonnet-5-5-medium': {
        label: 'Claude Sonnet 5.5 (Medium)',
        shortLabel: 'Sonnet 5.5 Med',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_sonnet',
        i18nDescKey: 'proxy.model.claude_sonnet',
        group: 'Claude',
        tags: ['sonnet', '5.5', 'medium'],
    },
    'claude-sonnet-5-5-low': {
        label: 'Claude Sonnet 5.5 (Low)',
        shortLabel: 'Sonnet 5.5 Low',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_sonnet',
        i18nDescKey: 'proxy.model.claude_sonnet',
        group: 'Claude',
        tags: ['sonnet', '5.5', 'low'],
    },

    // Claude 4.6 系列
    'claude-sonnet-4-6': {
        label: 'Claude Sonnet 4.6',
        shortLabel: 'Sonnet 4.6',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_sonnet',
        i18nDescKey: 'proxy.model.claude_sonnet',
        group: 'Claude',
        tags: ['sonnet', '4.6'],
    },
    'claude-opus-4-6': {
        label: 'Claude Opus 4.6',
        shortLabel: 'Opus 4.6',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus',
        i18nDescKey: 'proxy.model.claude_opus',
        group: 'Claude',
        tags: ['opus', '4.6'],
    },
    'claude-opus-4-6-thinking': {
        label: 'Claude Opus 4.6 (Thinking)',
        shortLabel: 'Opus 4.6 TK',
        protectedKey: 'claude',
        Icon: Claude.Color,
        i18nKey: 'proxy.model.claude_opus_thinking',
        i18nDescKey: 'proxy.model.claude_opus_thinking',
        group: 'Claude',
        tags: ['opus', '4.6', 'thinking'],
    },

    // OpenAI / GPT-OSS 官方支持模型
    'gpt-oss-120b': {
        label: 'GPT-OSS 120B',
        shortLabel: 'GPT-OSS',
        protectedKey: 'gpt-oss',
        Icon: OpenAI.Avatar,
        i18nKey: 'proxy.model.gpt_oss',
        i18nDescKey: 'proxy.model.gpt_oss',
        group: 'Other',
        tags: ['openai'],
    },
    'gpt-oss-120b-medium': {
        label: 'GPT-OSS 120B (Medium)',
        shortLabel: 'GPT-OSS Med',
        protectedKey: 'gpt-oss',
        Icon: OpenAI.Avatar,
        i18nKey: 'proxy.model.gpt_oss',
        i18nDescKey: 'proxy.model.gpt_oss',
        group: 'Other',
        tags: ['openai', 'medium'],
    },
};

/**
 * 获取所有模型 ID 列表
 */
export const getAllModelIds = (): string[] => Object.keys(MODEL_CONFIG);

/**
 * 根据模型 ID 获取配置
 */
export const getModelConfig = (modelId: string): ModelConfig | undefined => {
    return MODEL_CONFIG[modelId.toLowerCase()];
};

/**
 * 动态计算组排序权重 (数字越小，优先级越高，越靠前)
 * 规则：
 * 1. Gemini 系列永远置顶 (Gemini 5 -> 50, Gemini 4 -> 60, Gemini 3 -> 70, Gemini 2.5 -> 75, 其他 Gemini -> 90)
 * 2. Claude 系列排第二 (权重 200)
 * 3. OpenAI 系列排第三 (权重 300)
 * 4. Other / Dynamic 兜底 (权重 500)
 */
export function getGroupPriority(group: string): number {
    const s = group.trim().toLowerCase();
    if (s.startsWith('gemini')) {
        const match = group.match(/gemini\s*(\d+(?:\.\d+)?)/i);
        const ver = match ? parseFloat(match[1]) : 0;
        // 数字代号越高的 Gemini 组，优先级越高 (5 -> 50, 4 -> 60, 3 -> 70, 2.5 -> 75)
        return Math.max(10, 100 - ver * 10);
    }
    if (s.includes('claude')) {
        return 200;
    }
    if (s.includes('codex')) {
        return 300;
    }
    if (s.includes('openai') || s.includes('gpt')) {
        return 310;
    }
    if (s.includes('workbuddy')) {
        return 350;
    }
    if (s.includes('freepi')) {
        return 400;
    }
    if (s.includes('qwen')) {
        return 440;
    }
    if (s.includes('zcode')) {
        return 460;
    }
    return 500;
}

/**
 * 泛化推导任意未知模型或未来模型的所属分组
 * 格式遵循：模型厂商-3.9/4/5-pro/flash/其他-xx
 */
export function inferModelGroup(modelIdOrName: string): string {
    const s = modelIdOrName.trim().toLowerCase();

    if (s.startsWith('gemini') || s.includes('gemini')) {
        const [maj, min] = extractModelVersion(s);
        if (maj >= 3) {
            return `Gemini ${maj}`; // 自动生成 Gemini 3, Gemini 4, Gemini 5 等动态高版本分组！
        } else if (maj === 2) {
            return min >= 5 ? 'Gemini 2.5' : 'Gemini 2';
        }
        return 'Gemini';
    }

    if (s.includes('claude') || s.includes('sonnet') || s.includes('opus') || s.includes('haiku')) {
        return 'Claude';
    }

    if (s.includes('gpt') || s.includes('openai') || s.includes('o1') || s.includes('o3') || s.includes('o4')) {
        return 'OpenAI';
    }

    if (s.includes('qwen') || s.includes('qwq')) {
        return 'Qwen';
    }

    return 'Other';
}

/**
 * 组排序权威优先级 (保留向后兼容导出)
 */
export const CANONICAL_GROUP_ORDER = ['Gemini 3', 'Gemini 2.5', 'Gemini', 'Claude', 'OpenAI', 'Other', 'Dynamic'];

/**
 * 从模型名称或 ID 中提取数字代号版本 (用于降序排列)
 * 例如:
 * "gemini-3.8-flash" -> [3, 8]
 * "gemini-3.7-flash-high" -> [3, 7]
 * "gemini-3.1-pro" -> [3, 1]
 * "gemini-3-flash" -> [3, 0]
 * "claude-opus-4-6" -> [4, 6]
 * "claude-sonnet-4-5" -> [4, 5]
 * "claude-haiku-4" -> [4, 0]
 * "gpt-4o" -> [4, 5]
 * "gpt-4" -> [4, 0]
 * "gpt-3.5-turbo" -> [3, 5]
 */
export function extractModelVersion(idOrName: string): [number, number] {
    const s = idOrName.toLowerCase();

    // 特殊匹配 OpenAI 与 Gemini 4 Orchestrator 全系 (Neon / Carbon / Argon)
    if (s.includes('gemini-pro-orchestrator')) return [4, 0];
    if (s.includes('gpt-4o')) return [4, 5];
    if (s.includes('gpt-4')) return [4, 0];
    if (s.includes('gpt-3.5')) return [3, 5];

    // 匹配如 4-6, 4.6, 3.8, 3-8, 2.5, 3.5, 3.7
    const match = s.match(/(?:gemini|claude|opus|sonnet|haiku|gpt)[-_ ]*(\d+)[._-](\d+)/i)
        || s.match(/(\d+)[._-](\d+)/);

    if (match) {
        return [parseInt(match[1], 10), parseInt(match[2], 10)];
    }

    // 匹配单一主版本如 gemini-3, claude-4
    const singleMatch = s.match(/(?:gemini|claude|gpt)[-_ ]*(\d+)/i) || s.match(/(\d+)/);
    if (singleMatch) {
        return [parseInt(singleMatch[1], 10), 0];
    }

    return [0, 0];
}

/**
 * 档位细分优先级 (同版本内从高往低排)
 */
export function getModelTierPriority(id: string): number {
    const s = id.toLowerCase();
    let score = 0;

    // 1. 旗舰类型权重
    if (s.includes('opus')) score += 50;
    else if (s.includes('pro')) score += 40;
    else if (s.includes('sonnet')) score += 30;
    else if (s.includes('flash')) score += 20;
    else if (s.includes('haiku')) score += 10;
    else if (s.includes('image')) score += 5;

    // 2. 档位权重: high/agent > thinking > medium > (base) > low > lite
    if (s.includes('high') || s.includes('agent')) score += 9;
    else if (s.includes('thinking')) score += 7;
    else if (s.includes('medium')) score += 5;
    else if (s.includes('tiered')) score += 3;
    else if (s.includes('low')) score += 1;
    else if (s.includes('lite')) score -= 5;

    return score;
}

/**
 * 权威模型降序比较函数：
 * 1. 组优先：优先展示 Gemini 系列模型，再展示 Claude 模型，后接 Other/Dynamic
 * 2. 数字代号降序：从高到低倒序排（3.8 > 3.7 > 3.5 > 3.1, 4.6 > 4.5）
 * 3. 同版本内档位降序：high > medium > low
 */
export function compareModelsDesc<T extends { id: string; name?: string; group?: string }>(a: T, b: T): number {
    const grpA = a.group || inferModelGroup(a.id);
    const grpB = b.group || inferModelGroup(b.id);

    const prioA = getGroupPriority(grpA);
    const prioB = getGroupPriority(grpB);

    // 1. 组优先：优先展示 Gemini 系列模型 (数字代号高组优先，如 Gemini 5 > Gemini 4 > Gemini 3)，再展示 Claude 模型，后接 Other/Dynamic
    if (prioA !== prioB) {
        return prioA - prioB;
    }

    // 2. 组内提取数字代号版本，从高往低降序排序 (例如: 3.9 > 3.8 > 3.7 > 3.5 > 3.1)
    const [majA, minA] = extractModelVersion(a.id);
    const [majB, minB] = extractModelVersion(b.id);

    if (majA !== majB) {
        return majB - majA; // 降序：5 > 4 > 3 > 2
    }
    if (minA !== minB) {
        return minB - minA; // 降序：3.9 > 3.8 > 3.7 > 3.5 > 3.1
    }

    // 3. 版本相同时，按性能档位高低降序 (Pro > Flash > Lite, High > Med > Low)
    const tierA = getModelTierPriority(a.id);
    const tierB = getModelTierPriority(b.id);
    if (tierA !== tierB) {
        return tierB - tierA;
    }

    // 4. 兜底稳定排序
    return a.id.localeCompare(b.id);
}

/**
 * 对模型列表进行排序 (统一倒序/最新优先)
 * @param models 模型列表
 * @returns 排序后的模型列表
 */
export function sortModels<T extends { id: string; name?: string; group?: string }>(models: T[]): T[] {
    return [...models].sort(compareModelsDesc);
}

// ── 模型分类与保护键（实现在 src/utils/modelCategory.ts，此处只 re-export）───

export {
    categorizeModel,
    getModelProtectionKey,
    getModelDisplayName,
    findQuotaModel,
    findImageQuotaModel,
    ensurePinnedImageSelector,
    DEFAULT_IMAGE_PIN_SELECTOR,
    resolveQuotaModels,
    extractGemini4Codename,
    isArgonModel,
    isDedicatedG4Group,
    extractGroupQuotaPercentage,
    type ModelCategory,
    type QuotaModelSelection,
} from '../utils/modelCategory';
