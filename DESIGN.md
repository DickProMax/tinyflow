# TinyFlow — Windows 11 Fluent 2 旗舰原生设计规范（DESIGN.md）

> 本文档是 **TinyFlow** 界面视觉与交互设计的唯一真实来源（Single Source of Truth）。所有对 `src/ui/`、`src/config.rs` 及托盘菜单的 UI 修改均须遵循本规范，确保在不引入 WebView2 / 第三方 GUI 框架、不牺牲低功耗基因的前提下，达到 Windows 11 第一方旗舰应用水准。

---

## 1. 设计北极星与反模式清单（Anti-Patterns）

### 1.1 目标气质
对标 **Windows 11「设置」**、**WinUI 3 Gallery** 与 **Windows 媒体播放器**：
- **克制且通透**：让 DWM **Mica** 原生采样桌面壁纸色彩作为窗口最底层呼吸感，不被多余不透明色块或装饰波浪遮盖。
- **材质层级分明**：通过“Mica 底层 → 柔和内容层 / 卡片表面 → 非对称高光描边 (`ControlElevationBorder`) → 唯一主 CTA 强调色”建立清晰的 Z 轴物理纵深。
- **高信噪比与工具感**：参数可读、数字等宽零抖动、操作路径最短，信息图标与提示不喧宾夺主。

### 1.2 绝对禁止清单（面向 AI 与开发者的硬约束）
1. **禁止在 `Win11` 主题下启用任何装饰性波浪或顶部色洗**：`ambient_waves` 必须保持 `false`，`bg_wash_top` / `bg_wash_mid` 必须保持全透明（`alpha = 0.0`）。
2. **禁止在深色模式下对卡片使用高亮度白色描边**：亮白描边在深色 Mica 上会产生廉价“Web 毛玻璃拟态（Glassmorphism）”感。深色卡片外框应优先遵循 WinUI `CardStrokeColorDefault` 的暗调半透明边界（或极低透明度的中性微边）。
3. **禁止整页滥用实心 `Accent` 色块**：
   - 分段选择器（Segmented Control）选中项、版本号胶囊、状态栏分隔线**禁止**大面积使用高饱和 `Accent` 填充或彩色渐变。
   - **单一视觉锚点原则**：每一屏通常只保留 **1 个 Primary Accent CTA**（如「导入壁纸」或「启动引擎」），其余交互由中性抬升表面（Elevated Surface）和精细描边承担。
4. **禁止无节制的常驻高帧率 UI 动画**：TinyFlow 的核心卖点是约 1.2 MB 常驻守护进程与极低显存/CPU 占用。所有 UI 过渡动画**只能**在交互触发时启动按需计时器，过渡完成后立即 `KillTimer`，静置状态严格保持 **0 帧重绘**。
5. **禁止破坏多语言与无障碍对比度**：所有色值调整必须通过 `src/ui/theme.rs` 中既有的 WCAG AA 对比度单测（`contrast_ratio >= 4.5`），且不得依赖固定像素宽度截断 `zh / ja / en / es / fr` 五语言文案。

---

## 2. 现状视觉诊断（基于 `src/ui/` 源码审计）

结合当前 `src/ui/` 实现，距离“纯粹 Win11 旗舰原生感”存在以下 7 项核心差距：

| 序号 | 现状问题 | 代码位置 | 旗舰原生改进方向 |
| :--- | :--- | :--- | :--- |
| **1** | **Shell 材质主次反转**：左侧导航栏覆盖了较厚的 `header_bg` 并带硬 1px 竖线，而右侧主体区完全裸露 Mica | [renderer.rs](src/ui/renderer.rs) (`draw_ambient_flow_backdrop`)、[theme.rs](src/ui/theme.rs) | 左侧导航区保持纯粹透亮的原生 Mica（仅做极微弱甚至无额外底色），右侧主体通过留白与 `LayerFill` / 卡片表面自然建立层次 |
| **2** | **状态栏顶部分割线带彩色渐变**：使用 `accent_start` 到 `divider` 的渐变线，打破底部静谧感 | [mod.rs](src/ui/mod.rs) (`draw_status_bar`) | 改为统一的中性 1px `divider` 细线（`DividerStrokeColorDefault`），状态栏文字降噪 |
| **3** | **默认主题与系统 Accent 色阶粗糙**：默认主题为 `UiThemeStyle::Warm`；`read_system_accent_color` 仅读取单个 `DWM\AccentColor` 并做线性提亮 | [config.rs](src/config.rs)、[theme.rs](src/ui/theme.rs) | 新安装默认采用 `UiThemeStyle::Win11`；优先解析注册表 `Explorer\Accent\AccentPalette`（8 阶系统色板），精确区分填充色与文字强调色 |
| **4** | **缺少 Fluent 2 非对称高光描边 (`ControlElevationBorder`)**：当前卡片和按钮仅使用单色 `stroke_round_rect` 或硬顶线 `fill_glass` | [renderer.rs](src/ui/renderer.rs) (`fill_glass`)、[widgets.rs](src/ui/widgets.rs) | 为卡片和控件实现“顶部 1px 微亮 → 底部 1px 微暗”的非对称线性渐变描边，呈现 WinUI 3 标志性物理微凸质感 |
| **5** | **Segmented Control 滥用实心 `Accent`**：多行分段控件同时高亮高饱和纯色胶囊，整页色块过于跳跃 | [widgets.rs](src/ui/widgets.rs) (`draw_segmented_track`) | 选中项改为中性抬升表面胶囊（Elevated Pill）+ 立体微描边或底部短指示条，不再用高饱和 `Accent` 铺满选中块 |
| **6** | **排版阶梯偏平与 `(i)` 气泡偏密**：页面主标题 `font_display` 仅 20pt，正文 13pt；大量 `(i)` 圆形信息图标打断阅读流 | [renderer.rs](src/ui/renderer.rs)、[widgets.rs](src/ui/widgets.rs) | 主标题提升至 `28.0` DIP 建立页面锚点，正文调至 `14.0` / 副标题 `12.0`；常用行向 Win11 `SettingsCard`（图标 + 标题 + 副标题说明）演进，仅在专业参数保留 `(i)` |
| **7** | **交互态缺失按压态（Pressed）、焦点环与微缓动**：按钮/导航/开关目前仅响应 `hovered`，点击无即时下沉收缩感，切换 0ms 硬跳 | [widgets.rs](src/ui/widgets.rs)、[mod.rs](src/ui/mod.rs) | 补齐 Rest / Hover / Pressed / Disabled 四态与键盘 Tab 双环焦点框，并引入按需触发的 100–167ms 缓动 |

---

## 3. Fluent 2 色彩与材质 Token 映射表（直通 `src/ui/theme.rs`）

### 3.1 窗口背景材质（DWM Backdrop）
- **标准主窗口**：保持 `DWMSBT_MAINWINDOW`（Mica），在 [theme.rs](src/ui/theme.rs) 的 `apply_win11_mica` 中已启用全客户区 `DwmExtendFrameIntoClientArea(-1)` 与 `DWMWCP_ROUND`。
- **可选增强（Mica Alt）**：若希望左侧导航栏与右侧主工作区呈现更显著的微软现代分层感，可评估使用 `DWMSBT_TABBEDWINDOW`（Mica Alt，即 `DWM_SYSTEMBACKDROP_TYPE(4)`），由右侧内容层叠半透明 `layer_bg` 形成标准 Win11 双层结构。

### 3.2 默认主题色调：Antigravity 招牌配色体系（Obsidian Graphite / Cool Alabaster + Cobalt Blue）
默认 `UiThemeStyle::Win11` 保留纯粹的 Windows 11 Fluent 2 几何骨架与 DWM Mica 材质，同时将固定配色对齐 **Antigravity**：
- **Dark Mode（暗曜石黑灰 + 矢车菊钴蓝）**：
  - 主强调色 `accent`：`#8AB4F8`（`rgba(138, 180, 248, 1.0)`），文字强调色 `mint_text`：`#AECBFA`（`rgba(174, 203, 250, 1.0)`），按钮反白前景：`#0C0E12`（对比度 > 9:1）。
  - 内容表面以冷中性黑灰 `#1B1D22`（`layer_bg`）与 `#24272E`（`card_bg`）为主体，搭配 `#81C995` / `#FDD663` / `#8AB4F8` / `#C58AF9` / `#F28B82` Google/Antigravity Dark 语义色。
- **Light Mode（冷雪花瓷白 + Google 钴蓝）**：
  - 主强调色 `accent`：`#1967D2`（`rgba(25, 103, 210, 1.0)`），文字强调色 `mint_text`：`#174EA6`（`rgba(23, 78, 166, 1.0)`），按钮纯白前景：`#FFFFFF`（对比度 > 5.3:1）。
  - 内容表面以极净冷白 `#F8F9FC`（`layer_bg`）与 `#FFFFFF`（`card_bg`）搭配 `#1F2329` / `#5F6368` 石墨文字阶梯。
- **对比度红线**：`best_contrast_text` 必须确保 `accent_text` 与 `accent` 之间的对比度 ≥ `4.5`（WCAG AA）。

### 3.3 `ThemePalette` Win11（Antigravity 默认色调）Dark / Light 标准色值表

以下数值为 `ThemePalette::win11_palette_with_accent` 当前采用的 Antigravity 招牌色板与 Fluent 2 材质混合值：

| 语义角色 | `ThemePalette` 对应字段 | Dark Mode (Obsidian Graphite) | Light Mode (Cool Alabaster) | 用途说明 |
| :--- | :--- | :--- | :--- | :--- |
| **左侧导航底色** | `header_bg` | `rgba(18, 19, 23, 0.32)` | `rgba(241, 243, 248, 0.38)` | 透出 Mica 底层的冷中性导航底色 |
| **右侧内容承托层** | `layer_bg` | `rgba(27, 29, 34, 0.62)` | `rgba(248, 249, 252, 0.72)` | `#1B1D22` / `#F8F9FC` 右侧主工作区承托层 |
| **状态栏底色** | `status_bg` | `rgba(19, 21, 26, 0.70)` | `rgba(241, 243, 248, 0.84)` | 底部信息栏半透明承托 |
| **卡片默认填充** | `card_bg` | `rgba(36, 39, 46, 0.68)` | `rgba(255, 255, 255, 0.92)` | `#24272E` / `#FFFFFF` 卡片表面 |
| **卡片悬停填充** | `card_hover` | `rgba(46, 50, 60, 0.82)` | `rgba(241, 245, 252, 0.98)` | `#2E323C` / `#F1F5FC` 悬停高亮 |
| **卡片外边框** | `card_border` | `rgba(255, 255, 255, 0.08)` | `rgba(15, 23, 42, 0.08)` | 克制中性微边框 |
| **卡片顶部高光** | `glass_rim` | `rgba(255, 255, 255, 0.055)` | `rgba(255, 255, 255, 0.96)` | 极细腻的顶部微光 |
| **控件默认填充** | `control_bg` | `rgba(46, 50, 58, 0.70)` | `rgba(255, 255, 255, 0.90)` | 按钮与次级交互表面 |
| **控件悬停填充** | `control_hover` | `rgba(58, 63, 74, 0.84)` | `rgba(241, 245, 252, 0.94)` | 控件悬停态 |
| **控件按压填充** | `control_pressed` | `rgba(32, 35, 42, 0.76)` | `rgba(232, 238, 248, 0.90)` | 控件按压态 |
| **控件立体顶边** | `control_border_top` | `rgba(255, 255, 255, 0.125)` | `rgba(15, 23, 42, 0.07)` | `ControlElevationBorder` 渐变起点 (`y = 0`) |
| **控件立体底边** | `control_border_bottom` / `control_border` | `rgba(0, 0, 0, 0.28)` / `rgba(255, 255, 255, 0.095)` | `rgba(15, 23, 42, 0.16)` / `rgba(15, 23, 42, 0.10)` | `ControlElevationBorder` 渐变终点 (`y = 1`) 与常规描边 |
| **控件强描边** | `control_strong_border` | `rgba(166, 174, 188, 0.56)` | `rgba(95, 99, 104, 0.52)` | Toggle Off 外框 / Slider 未激活边界 |
| **导航悬停 / 按压** | `nav_hover` / `nav_pressed` | `rgba(138, 180, 248, 0.09)` / `0.055` | `rgba(25, 103, 210, 0.07)` / `0.042` | Cobalt Blue 极轻幽灵态 |
| **分割线** | `divider` | `rgba(255, 255, 255, 0.08)` | `rgba(15, 23, 42, 0.068)` | 极细中性分割线 |
| **主 / 次 / 弱化文本** | `text_primary` / `text_secondary` / `text_tertiary` | `#F1F3F6` (`0.98`) / `#A6AEBC` (`0.86`) / `#808896` (`0.66`) | `#1F2329` (`0.96`) / `#5F6368` (`0.92`) / `#80868B` (`0.84`) | Antigravity 石墨阶梯文本 |
| **主强调色** | `accent` / `mint_text` | `#8AB4F8` / `#AECBFA` | `#1967D2` / `#174EA6` | Antigravity Cobalt Blue |
| **状态：Active** | `status_active` | `rgba(129, 201, 149, 1.0)` | `rgba(24, 128, 56, 1.0)` | `#81C995` / `#188038` |
| **状态：Eco / Warn** | `status_eco` | `rgba(253, 214, 99, 1.0)` | `rgba(176, 96, 0, 1.0)` | `#FDD663` / `#B06000` |
| **状态：Paused** | `status_paused` | `rgba(138, 180, 248, 1.0)` | `rgba(25, 103, 210, 1.0)` | `#8AB4F8` / `#1967D2` |
| **状态：Hibernated** | `status_hibernated` | `rgba(197, 138, 249, 1.0)` | `rgba(132, 48, 206, 1.0)` | `#C58AF9` / `#8430CE` |
| **状态：Danger** | `danger` | `rgba(242, 139, 130, 1.0)` | `rgba(217, 48, 37, 1.0)` | `#F28B82` / `#D93025` |

> **注意**：`Warm` 与 `Ocean` 主题作为用户可选视觉风格仍可保留，但其底层 `ControlElevationBorder`、四态交互反馈与排版空间网格应共享同一套高质量骨架。

---

## 4. 排版与空间网格规范（直通 `src/ui/renderer.rs` & `metrics.rs`）

### 4.1 字体族选择（DirectWrite）
- **英文 / 西班牙语 / 法语 (`En` / `Es` / `Fr`)**：优先检测系统是否安装 **`Segoe UI Variable Text`**（标题层级优先 **`Segoe UI Variable Display`**），未命中时回退至 `Segoe UI`（兼容部分精简环境）。
- **简体中文 (`Zh`)**：保持 `Microsoft YaHei UI`。
- **日语 (`Ja`)**：保持 `Yu Gothic UI`。
- **图标字体**：继续优先 `Segoe Fluent Icons`，回退 `Segoe MDL2 Assets`。
- **等宽数字**：所有时间、FPS、分辨率、百分比、RAM/VRAM 数值统一通过 `draw_text_tabular` 应用 `DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES`，消除实时刷新时的像素跳动。

### 4.2 WinUI 3 Type Ramp（字号与字重阶梯，单位 DIP）

| 层级名称 | 当前对应字段 | 建议字号 | 字重 (`DWRITE_FONT_WEIGHT`) | 使用场景 |
| :--- | :--- | :---: | :--- | :--- |
| **Title** | `font_display` | **28.0** | `SEMI_BOLD` (600) | 每页顶部主标题（如「壁纸」「播放」「节能」「系统」），建立页面第一视觉锚点 |
| **Subtitle** | `font_title` | **20.0** | `SEMI_BOLD` (600) | 弹窗大标题、导航品牌主标或重要区块主标 |
| **BodyStrong** | `font_heading` / `font_body_semi` | **14.0** | `SEMI_BOLD` (600) | 分区小标题（Section Header）、主按钮文字、选中导航项、重要读数 |
| **Body** | `font_body` | **14.0** | `NORMAL` (400) | 设置项标题（`SettingsCard` 主行）、次要按钮文字、常规正文 |
| **Caption** | `font_small` / `font_tooltip` | **12.0** | `NORMAL` (400) | `SettingsCard` 副标题说明、状态栏、时间戳、开关状态字、Tooltips |
| **Micro** | `font_caption` | **11.0** | `SEMI_BOLD` (600) | 极小角标、派生副本标签（如 `2K`、`1080P`） |

### 4.3 空间网格与圆角常量（`src/ui/metrics.rs`）
严格遵守 **4 DIP 基准网格**：
- **间距阶梯**：`SP_1 = 4.0`、`SP_2 = 8.0`、`SP_3 = 12.0`、`SP_4 = 16.0`、`SP_5 = 24.0`，大区块间距 `SECTION_GAP = 28.0`。
- **圆角阶梯（对齐 WinUI 3 CornerRadius）**：
  - `R_INNER = 4.0`（Segmented 内部滑块、小徽章）
  - `R_CTRL = 4.0`（标准按钮、输入框、下拉框、导航选中项 —— WinUI 3 控件圆角为 **4px**，比 6px 更利落原生）
  - `R_CARD = 8.0`（`SettingsCard`、视频卡片、弹窗容器 —— **8px**）
  - `R_OVERLAY = 8.0`（右键上下文菜单、Popover、托盘菜单 —— **8px**）
- **核心尺寸**：
  - 左侧导航展开宽：`NAV_W = 200.0`（或保持 `184.0–200.0`），折叠宽 `NAV_W_COMPACT = 56.0`，导航项高 `NAV_ITEM_H = 36.0`，项间距 `4.0`。
  - `SettingsCard` 单行标准高 `56.0`（带副标题描述 `64.0`–`68.0`），分组内行高 `H_ROW = 48.0`。
  - 内容区最大宽 `CONTENT_MAX_W = 880.0`，页面左右内边距 `PAGE_PAD_X = 24.0`，顶部内边距 `PAGE_PAD_TOP = 20.0`。

---

## 5. 核心组件精修规范（直通 `src/ui/widgets.rs` / `mod.rs` / `tray_menu.rs`）

### 5.1 立体微凸描边：`draw_elevation_border`（底层基础设施）
在 `D2DRenderer` 新增或重构描边原语，取代单一颜色的 `stroke_round_rect`：
- **实现原理**：使用与控件同高的垂直线性渐变画刷（`ID2D1LinearGradientBrush`，起点 `(0, top)` → 终点 `(0, bottom)`）：
  - 正常控件（非 Accent 填充）：`top` 用 `control_border_top`，`bottom` 用 `control_border_bottom`（1px 线宽）。
  - Accent 填充按钮（Primary CTA）：顶部微亮 `rgba(255, 255, 255, 0.14)` → 底部 `rgba(0, 0, 0, 0.20)`（Dark 模式 bottom 可为 `0.14`）。
- **卡片微光收敛**：`draw_card` 在 `Win11` 主题下优先绘制纯粹的 `card_bg` + 1px `card_border`（或极克制的非对称描边），不再在顶部单独画一条生硬的水平白线 `fill_glass`。

### 5.2 NavigationView（左侧导航栏）
- **背景**：完全透明，让窗口底层 Mica 自然穿透；右侧分割仅用极细分隔线或依靠右侧内容区 `layer_bg` 的边界自然形成。
- **品牌区**：图标 `24×24` + 标题 `TinyFlow`（`font_title` 或 `BodyStrong`）；**移除**当前 `mint_soft` 彩色版本号胶囊，改为 `v1.2.0` 纯文本（`12.0` DIP，`text_tertiary`），大幅减少左上角干扰色块。
- **导航项**：
  - 未选中态：透明背景，`16px` 图标（`text_secondary`）+ `14px` 文字（`text_primary`）；Hover 时填充 `nav_hover`（`R_CTRL = 4.0`）。
  - 选中态：填充 `nav_hover`（略加强至 `SubtleFillColorSecondary`）；左侧内距 `2px` 处绘制 **`3px × 16px`、`radius = 1.5` 的纯色 `p.accent` 竖条**（`Win11` 主题下禁止三色渐变）；文字保持 `Body`（400）或 `BodyStrong`（600），图标使用 `p.accent`。
- **底部引擎状态卡**：去掉状态圆点外圈过大的半透明发光晕圈（或收缩为 1px 微环），使用与主体一致的 `card_bg` + `card_border` 规范，保持紧凑克制。

### 5.3 SettingsCard（设置行与分组卡片）
模仿 Windows 11「设置」的标准语法：
- **布局模式**：推荐“独立卡片（`R_CARD = 8.0`，卡片间 `gap = 4px`）”或“主卡片内 `1px divider` 分隔（左右缩进 `16px`）”。
- **内部结构**：
  - 左侧可选 `16×16` `Segoe Fluent Icons` 图标（距左 `16px`，`text_secondary`）。
  - 中间标题区：统一采用单行紧凑布局（`H_ROW = 48.0` DIP，`14px Body` 主标题），**不内联多行小字说明**。
  - **统一圈内 `(i)` 提示图标**：所有带说明参数的设置项统一在标题右侧放置 `r = 6.5` 圆形 `(i)` 按钮，点击弹出规范化多语言浮层气泡（`11.5px`，自动避让边界与底栏），保证全页卡片密度与节奏高度一致。

### 5.4 Button（按钮体系）
统一 `H_CTRL = 32.0`（或 `30.0`），`R_CTRL = 4.0`，完整实现 4 种交互态：
1. **Primary Button（主按钮，每屏最多 1 个）**：
   - Rest：`p.accent` 纯色填充 + Accent 版 `ControlElevationBorder` + `p.accent_text`。
   - Hover：混合 ~8–10% 亮/暗偏移的 `accent_hover`。
   - Pressed：整体透明度降至 `0.90`（文字微弱降至 `0.80`）。
2. **Secondary Button（次级按钮）**：
   - Rest：`control_bg` + `ControlElevationBorder` + `text_primary`。
   - Hover：`control_hover` + `ControlElevationBorder`。
   - Pressed：`control_pressed` + 均匀 `control_border`（取消底部重阴影以体现“按下贴平”的物理感）。
3. **Subtle / Icon Button（图标按钮 / 工具栏按钮）**：
   - Rest：无边框无底色；Hover：`nav_hover`；Pressed：`nav_pressed`；危险操作仅在 Hover/Pressed 时显露 `danger` 色。

### 5.5 Segmented Control（分段选择器）
**重点改造项**（消除多行同时高亮实心 Accent 色块的视觉噪音）：
- **轨道**：`control_bg` + `1px` `control_border`（`R_CTRL = 4.0`，内边距 `3px`）。
- **选中项**：使用**中性抬升表面胶囊**（Dark: `rgba(255, 255, 255, 0.11)`；Light: `rgba(255, 255, 255, 0.96)`）+ 细腻微描边（或底部 `16px × 2.5px` 的 `p.accent` 短指示条），文字用 `BodyStrong` + `text_primary`。
- **效果**：既一眼看清当前选中值，又绝不与页面主 CTA 抢焦点。

### 5.6 ToggleSwitch（开关）
对齐 WinUI 3 `ToggleSwitch` 黄金比例（`40×20` DIP，全圆角 `10.0`）：
- **Off 态**：
  - 轨道：透明或极轻 `control_bg` + `1px` **`control_strong_border`**（高对比度外框）。
  - 圆点：`12px` 直径实心圆（`text_secondary`）；Hover 时放大至 `14px`；Pressed 时横向拉宽为 `17×14px` 胶囊。
- **On 态**：
  - 轨道：`p.accent` 纯色填充（无外描边）。
  - 圆点：`12px`（Hover `14px`，Pressed `17×14px`）实心圆，颜色为 `p.accent_text`。
- **状态文本**：开关左侧 `On / Off` 使用 `12px Caption`、`text_secondary`，清晰对齐。

### 5.7 Slider（滑块）
在现有高水准的 `draw_slider_row` 基础上精修：
- **轨道**：`4px` 高，未激活部分使用 `control_strong_border`（约 `0.40` 透明度），激活部分使用 `p.accent`。
- **Thumb**：双层同心圆（外盘 `18px` 直径，带柔和底投影与 `1px` 描边；内芯默认 `10px` `p.accent`，Hover 放大至 `12px`，Dragging 时缩小至 `8px` 形成“按住锁定”手感，仅在 Dragging 时显示克制外光晕）。

### 5.8 Status Bar & Context / Tray Menu
- **Status Bar**（`H_STATUS = 28.0`）：
  - 移除彩色渐变顶线，改为 `1px` `divider` 水平细线。
  - 左侧运行态圆点去掉大光晕（仅保留清晰 `6px` 直径实心状态点），文字使用 `12px Caption` + 等宽数字，保持低调工具栏质感。
- **Context Menu & Tray Menu**（`tray_menu.rs` & `draw_card_context_menu`）：
  - 圆角统一 `R_OVERLAY = 8.0`，背景使用高不透明度的实心/亚克力近似表面（Dark `rgba(44, 44, 44, 0.96)`，Light `rgba(249, 249, 249, 0.96)`）+ `1px` 外框 + 柔和多层阴影。
  - 行高 `32.0` DIP，内部左右 padding `12.0`，悬停使用 `nav_hover`（`R_CTRL = 4.0` 内缩 `4px`），分隔线上下留白均匀（`4px`）。

---

## 6. 动效与功耗红线

遵循 **WinUI 3 Fluent Motion** 与 **TinyFlow 按需渲染原则**：
1. **缓动函数**：状态进入/切换统一使用 **FastOutSlowIn**（近似 `cubic-bezier(0.0, 0.0, 0.0, 1.0)`，即前端极快响应、后端柔和落定），避免线性匀速或弹跳过冲。
2. **时长标准**：
   - Hover / Pressed 透明度与微缩放：**`83ms – 120ms`**
   - Toggle 滑块位移 & 导航 `3px` 指示条缩放：**`150ms – 167ms`**
   - 弹窗 / 上下文菜单淡入：**`150ms`**
3. **功耗硬约束**：
   - 仅当某个控件动画进度 `t < 1.0` 时才维持轻量动画定时器（如 60Hz `~16ms` 帧间隔）；所有动画收敛到 `1.0` 后**立刻 `KillTimer`**。
   - 不在空闲界面运行任何常驻呼吸光晕或周期重绘。

---

## 7. 分阶段实施路线图与验收清单

### Phase 1：骨架去杂与 Win11 原生底座（改动小、视觉提升最明显）
1. 在 `src/config.rs` 中将新用户默认 `ui_theme` 从 `UiThemeStyle::Warm` 调整为 `UiThemeStyle::Win11`（保留用户已有配置向后兼容）。
2. 在 `src/ui/theme.rs` 实现 `AccentPalette` 8 阶色板读取与精确 Fluent 2 `ThemePalette`（Dark / Light）重调，并确保现有 WCAG AA 单测全部通过。
3. 在 `src/ui/renderer.rs` 调整 `draw_ambient_flow_backdrop`：使 `Win11` 主题左侧导航栏透出纯粹 Mica，同时在 `D2DRenderer` 新增 `draw_elevation_border`（上下渐变描边）。
4. 在 `src/ui/mod.rs` 移除 `draw_status_bar` 顶部的彩色渐变线与 `draw_nav_rail` 的彩色版本号胶囊；缩小过度发光的状态圆点光晕。
5. 在 `src/ui/widgets.rs` 更新 `draw_segmented_track` 为中性抬升胶囊（停止实心 Accent 铺满），并将 `R_CTRL` 统一为 `4.0`。

### Phase 2：旗舰排版与组件四态精修
1. 在 `src/ui/renderer.rs` 与 `src/i18n.rs` 优先支持 `Segoe UI Variable`，并升级 Type Ramp（`Title = 28.0`, `Body = 14.0`, `Caption = 12.0`）。
2. 在 `src/ui/mod.rs` 追踪 `mouse_down` / `pressed_region` 状态，为 `Button`、`ToggleSwitch`、`NavItem`、`Card` 补齐 Pressed 交互态与 120–167ms 按需微动画。
3. 逐步将「播放」「节能」「系统」页的高频设置行升级为带有左侧 `16px` 图标与副标题描述的 `SettingsCard` 结构，精简多余的 `(i)` 图标。

### Phase 3：原生外壳一体化（进阶可选）
1. 评估通过 `WM_NCCALCSIZE` 将窗口标题栏与客户区融为一体（自绘极简标题栏 + 右上角标准三键，彻底消除默认 Win32 标题栏边界，呈现完整一体的 Windows 11 设置页观感）。
2. 增加键盘 `Tab` 焦点双环（外环 `2px text_primary` + 内环 `1px` 反色）以完善无障碍体验。
3. 同步按 32px 行高与 8px 圆角打磨 `src/ui/tray_menu.rs` 与卡片右键菜单。

### 视觉 QA 验收清单
每次 UI 改动提交前，必须核对以下全部条目：
- [ ] **双模式检查**：Windows 深色模式 & 浅色模式下均无死白刺眼框、无灰蒙低对比文字。
- [ ] **系统主题色适配**：切换 Windows 系统 Accent 为蓝/绿/紫/橙时，按钮文字对比度均保持清晰（`cargo test --locked` 全绿）。
- [ ] **多 DPI 缩放**：在 `100%`、`125%`、`150%` DPI 下 `1px` 描边清晰、文字无裁切、圆角无锯齿。
- [ ] **窄屏折叠态**：窗口缩至最小宽度 `600×460` DIP 时，左侧导航自动折叠为 `56px` 图标栏，控件自动换行且无重叠。
- [ ] **静置 0 功耗**：界面静止 1 秒后无多余 `WM_PAINT` 触发，GPU/CPU 占用回落至 0%。
