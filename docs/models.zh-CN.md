# 模型

[English](models.md) | 中文 · [← 返回首页](../README.zh-CN.md)

Laverock 的安装包不含模型权重：包里是应用本身，模型按需安装。每个模型就是
一个带 `engine.json` 清单的目录，因此安装模型从不需要更新应用。

## 安装

**在应用里** —— 打开 **模型** 页，在卡片上点击安装。下载日志实时滚动到卡片中并
显示进度条，完成后引擎列表自动刷新。失败的安装可以从同一张卡片重试；脚本都是
可重复执行的。

**在命令行** —— 应用执行的就是这些脚本，无界面安装与 CI 可以直接调用：

```sh
./scripts/download-zipvoice.sh     # ZipVoice，约 160 MB，中英，ONNX
./scripts/download-kokoro.sh       # Kokoro-82M，约 135 MB（INT8；含 fp32 约 450 MB），8 种语言，预置音色
./scripts/download-stt.sh          # SenseVoice 语音识别，约 234 MB，自动转写
./scripts/download-stt-firered.sh  # FireRedASR2 CTC 语音识别，约 496 MB，更准确
./scripts/download-stt-firered-aed.sh  # FireRedASR2 AED 语音识别，约 799 MB，最准确
./scripts/download-stt-qwen3.sh    # Qwen3-ASR 0.6B 语音识别，约 837 MB，带标点、30 种语言
./scripts/download-voxcpm2.sh      # VoxCPM2，约 3.3 GB，30 种语言，GGUF
./scripts/download-qwen3tts.sh     # Qwen3-TTS 走 audio.cpp，约 2.8 GB GGUF（共用运行时）
./scripts/download-longcat.sh      # LongCat-AudioDiT 1B，隔离 venv + 5.7 GB 权重
./scripts/download-dots.sh         # dots.tts SOAR，48 kHz，audio.cpp 运行时 + 3 GB GGUF
./scripts/download-cosyvoice.sh    # CosyVoice3 0.5B，2.3 GB GGUF（共用运行时）
./scripts/download-ming3tts.sh     # Ming-3.0-tts 0.5B，venv + 约 3 GB 权重
./scripts/download-chatterbox.sh   # Chatterbox 多语种，venv + 约 5 GB
./scripts/download-indextts2.sh    # IndexTTS-2，3.6 GB Q8_0 GGUF（共用运行时）
./scripts/download-mosstts.sh      # MOSS-TTS-Delay，仅 macOS/Linux，约 10 GB 权重
./scripts/download-ace-step.sh     # ACE-Step 1.5 Turbo 音乐，BF16 约 10 GB（共用运行时）
./scripts/download-stable-audio.sh # Stable Audio 3 Small Music，Q8_0 约 1.7 GB（共用运行时）
./scripts/download-yue2.sh         # YuE2 3B 音乐，Q8_0 约 4.5 GB（CC BY-NC 4.0，共用运行时）
./scripts/download-minimax-music.sh # MiniMax Music 3，Q4_0 约 8.4 GB（共用运行时）
./scripts/download-seedvc.sh       # Seed-VC 变声，Q8_0 约 3.1 GB（共用运行时）

# 变体
QWEN3TTS_MODE=custom ./scripts/download-qwen3tts.sh    # 1.7B 预置音色（默认）
QWEN3TTS_MODE=design ./scripts/download-qwen3tts.sh    # 1.7B 声音设计
QWEN3TTS_MODE=clone ./scripts/download-qwen3tts.sh     # 0.6B Base 克隆，约 2.0 GB
MING3TTS_VARIANT=voice_design ./scripts/download-ming3tts.sh
MING3TTS_VARIANT=multilingual ./scripts/download-ming3tts.sh
MING3TTS_VARIANT=ip ./scripts/download-ming3tts.sh        # Ming 内置音色
LONGCAT_MODEL=meituan-longcat/LongCat-AudioDiT-3.5B ./scripts/download-longcat.sh
DOTS_MODEL=dots.tts-mf ./scripts/download-dots.sh         # 4 步 MeanFlow 导出
ACE_STEP_QUANT=q8_0 ./scripts/download-ace-step.sh        # 约 6.2 GB 音乐导出
STABLE_AUDIO_VARIANT=sfx ./scripts/download-stable-audio.sh    # 音效，默认 8 秒
STABLE_AUDIO_VARIANT=medium ./scripts/download-stable-audio.sh # 更大的音乐模型，约 3.6 GB
YUE2_QUANT=q4_0 ./scripts/download-yue2.sh                     # 约 2.9 GB 音乐导出
MINIMAX_MUSIC_QUANT=q8_0 ./scripts/download-minimax-music.sh   # 约 13.4 GB 音乐导出
SEEDVC_QUANT=f16 ./scripts/download-seedvc.sh             # 约 3.6 GB 变声导出
```

脚本会读取 **设置 → 下载网络** 中的代理与镜像设置（`HTTP_PROXY` /
`HTTPS_PROXY` / `ALL_PROXY`、`HF_ENDPOINT`、`PIP_INDEX_URL`），见
[配置](configuration.zh-CN.md)。Windows 上首次应用内安装会自动下载便携 Git
运行库（约 70 MB，无需手动安装 Git），之后直接复用。

模型写入 `<models 目录>/<目录名>/`。从源码运行时 models 目录是 `models/`，
打包版则是应用数据目录；Python 环境与构建工具放在它旁边的 tools 目录。

## 目录

`<引擎 id>` 是 API、模型目录和 OpenAI 兼容接口中使用的名称。

| 引擎 id | 模型 | 模式 | 语言 | 下载体积 |
| --- | --- | --- | --- | --- |
| `sherpa-onnx-zipvoice-distill-int8-zh-en-emilia` | ZipVoice Distill INT8 | 克隆 | 中英 | 约 160 MB |
| `kokoro-int8-multi-lang-v1_0` | Kokoro-82M | 54 个预置音色 | 中英日法西意葡印地 | 约 135 MB（INT8）/ 含 fp32 约 450 MB |
| `sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17-int8` | SenseVoice Small INT8 | 语音识别 | 中英日韩粤 | 约 234 MB |
| `sherpa-onnx-fire-red-asr2-ctc-zh_en-int8-2026-02-25` | FireRedASR2 CTC INT8 | 语音识别 | 中英 + 20 多种方言 | 约 496 MB |
| `sherpa-onnx-fire-red-asr2-zh_en-int8-2026-02-26` | FireRedASR2 AED INT8 | 语音识别 | 中英 + 20 多种方言 | 约 799 MB |
| `sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25` | Qwen3-ASR 0.6B INT8 | 语音识别 | 30 种语言 + 中文方言 | 约 837 MB |
| `voxcpm2` | VoxCPM2 | 克隆、声音设计 | 30 种语言 | 约 3.3 GB |
| `longcat` | LongCat-AudioDiT 1B | 克隆 | 中英 | 约 7 GB（含 venv） |
| `dots` | dots.tts SOAR Q8_0 | 克隆 | 24 种语言 | 约 3.1 GB |
| `cosyvoice` | CosyVoice3 0.5B Q8_0 | 克隆、指令控制 | 9 种语言 + 粤语 | 约 2.3 GB |
| `qwen3tts-audiocpp-custom` | Qwen3-TTS 1.7B CustomVoice Q8_0 | 9 个预置说话人、指令 | 10 种语言 | 约 2.8 GB |
| `qwen3tts-audiocpp-design` | Qwen3-TTS 1.7B VoiceDesign Q8_0 | 声音设计、指令 | 10 种语言 | 约 2.8 GB |
| `qwen3tts-audiocpp-base` | Qwen3-TTS 0.6B Base Q8_0 | 克隆 | 10 种语言 | 约 2.0 GB |
| `ming3tts` | Ming-3.0-tts 0.5B | 克隆 | 中英德西法韩日 | 约 3 GB + venv |
| `ming3tts-design` | Ming-3.0-tts 0.5B | 声音设计、指令 | 同上 | 共用 |
| `ming3tts-multilingual` | Ming-3.0-tts 0.5B | 克隆、多语种 | 同上 | 共用 |
| `ming3tts-ip` | Ming-3.0-tts 0.5B | 预置音色 | 中英 | 共用 |
| `chatterbox` | Chatterbox Multilingual | 克隆 | 23 种语言 | 约 5 GB（含 venv） |
| `indextts2` | IndexTTS-2 Q8_0 | 克隆 | 中、英 | 约 3.6 GB |
| `mosstts` | MOSS-TTS-Delay | 克隆、多语种 | 20 种语言 | 约 10 GB（安装峰值约 16 GB） |
| `ace-step` | ACE-Step 1.5 Turbo | 文字生成音乐、歌词 | 50+ 种语言 | 约 10 GB（BF16）/ 约 6.2 GB（Q8_0） |
| `stable-audio-music` | Stable Audio 3 Small Music | 文字生成音乐、初始音频、局部重绘 | 英 | 约 1.7 GB（Q8_0）/ 约 2.4 GB（F16） |
| `stable-audio-sfx` | Stable Audio 3 Small SFX | 音效 | 英 | 约 1.7 GB（Q8_0）/ 约 2.4 GB（F16） |
| `stable-audio-medium` | Stable Audio 3 Medium | 文字生成音乐、初始音频、局部重绘 | 英 | 约 3.6 GB（Q8_0）/ 约 5.8 GB（F16） |
| `yue2` | YuE2 3B | 文字生成音乐、歌词 | 英 | 约 4.5 GB（Q8_0）/ 约 2.9 GB（Q4_0） |
| `minimax-music3` | MiniMax Music 3 | 文字生成音乐、歌词 | 中、英 | 约 8.4 GB（Q4_0）/ 约 13.4 GB（Q8_0） |
| `seed-vc` | Seed-VC | 变声（`vc`） | 不限语言 | 约 3.1 GB（Q8_0）/ 约 3.6 GB（F16） |
| `enhance` | 人声清理（GTCRN + BS-RoFormer） | 录音清理 | — | 约 165 MB |

四个 Ming 条目共用同一份权重、同一个 venv 和同一份运行时，只有第一个需要完整
下载，其余只增加几 KB 的清单。

`enhance` 不是引擎：它为素材库增加两个可选的清理步骤。降噪（GTCRN，
16 kHz）去掉室内底噪、风扇和车流声；人声分离（BS-RoFormer，44.1 kHz）去掉
背景音乐、只保留人声。降噪默认开启，一段短录音不到一秒即可完成；分离复用
audio.cpp 运行时，每段录音大约耗时 1–2 倍时长，因此需要手动选择。处理在
录音上传后进行，原始录音会保留，随时能在素材卡上换一种方式重新处理或恢复
原声。

## 能力标记

| 标记 | 含义 |
| --- | --- |
| `clone` | 需要参考音频（部分引擎还需要对应文字稿） |
| `preset-voices` | 内置音色；合成页隐藏声音库，改为音色选择器 |
| `voice-design` | 用自然语言描述在指令栏里创造音色 |
| `instruct` | 接受语气/语速描述，例如「用温和的语气，语速稍慢」 |
| `multilingual` | 可以朗读参考音频之外的语言 |
| `stt` | 语音识别，用于转写参考音频；不是 TTS 引擎 |
| `music` | 文字生成音乐 / 歌词生成歌曲；只出现在音乐页，不进入语音合成页 |

## 各引擎说明

**ZipVoice** —— 中英文零样本克隆，静态 ONNX 运行时。体积最小、CPU 上最快，
适合作为默认引擎。克隆必须提供参考音频对应的文字，两者都要准确，否则音色会漂移。

**Kokoro** —— 仅 82M 参数，CPU 上实时合成，54 个官方预置音色覆盖 8 种语言。
不支持克隆：在引擎参数里选择内置音色。纯 ONNX，无需 Python 或编译工具链。

模型有 INT8 与 fp32 两种导出。在 fp32 更快的机器上——CUDA 构建，或没有 AVX2
的 x86 CPU（此时 ONNX Runtime 的 INT8 算子会退化为标量实现）——安装脚本会一并
下载 fp32 文件，引擎自动优先使用它；其它机器只下载 135 MB 的 INT8。Apple
Silicon 保持 INT8：NEON 上量化模型表现很好，也不存在可优先的 CUDA 后端。两个
文件可以共存，删掉 `model.onnx` 即回退到 INT8。

**VoxCPM2** —— 30 种语言，支持零样本克隆与声音设计。通过 audio.cpp 原生运行时
推理（Windows 带 NVIDIA 显卡时使用 CUDA），与 dots.tts、CosyVoice3 共用，并常驻
在服务进程里。参考音频超过 14 秒时会从开头自动截断到静音点，建议使用 3–10 秒的
干净人声。M4 Pro 上 RTF 0.62，加载后内存约 6.5 GB。

**LongCat-AudioDiT** —— 直接工作在波形潜空间的 flow-matching 扩散模型，每次请求
可调 NFE 步数与引导强度（APG / CFG）。CUDA 上 fp16、其它平台 fp32；1B 版本约需
6 GB 内存。单次请求连同参考音频最多生成约 30 秒，建议使用 3–10 秒的提示音频。
克隆需要文字稿；只有参考音频里的语音明显多于文字稿时才会自动裁剪，读得慢但
内容完整的参考音频保持原样；数字串会转成中文读法，长文本会自动分段并以短停顿
拼接。

**dots.tts** —— 2B 连续 AR 模型，flow-matching 头部驱动 48 kHz AudioVAE，经
audio.cpp 运行（macOS 用 Metal，其它平台 CPU）。克隆默认的 x-vector 模式只需
参考音频，文字稿不准确也不影响；文字稿准确时「声纹 + 文字」相似度更高。模型常驻
在服务进程里，多次请求之间不必重新加载权重。M4 Pro 上 Q8_0 检查点实测：
RTF 1.39（见「速度」），加载后内存约 6.2 GB。

**CosyVoice3** —— 0.5B 流式 LLM TTS，与 dots.tts 共用 audio.cpp 运行时，和四个
audio.cpp 引擎一样跑在常驻服务里。三种模板：零样本克隆（参考音频 + 准确文字稿，
相似度最高）、跨语种克隆（仅凭声音，文字稿不可靠时使用）和指令控制（例如「用温和
的语气，语速稍慢」）。Top-K 与流解码步数可逐次调整。M4 Pro 上 RTF 0.30，加载后
内存约 3.3 GB。

**Qwen3-TTS** —— 12 Hz 多码本自回归模型，通过 audio.cpp 的 `qwen3_tts` 族跑在
共用的原生运行时上。三个安装：`custom`（1.7B CustomVoice，九个内置说话人
Vivian/Ryan/Sohee 等，可加语气指令）、`design`（1.7B VoiceDesign，按描述创造
音色）和 `base`（0.6B Base，凭参考音频零样本克隆）。不需要 Python 环境，权重
常驻在 audio.cpp 服务里，后续请求不再重新加载。下面那台 3060 Ti 台式机上，
1.7B CustomVoice 实测 RTF 0.25（首次请求固定开销约 6 秒），显存峰值约 4.4 GB。
请求耗时见上文「速度」。

**Ming-3.0-tts** —— 0.5B 稠密模型，在 Artificial Analysis「受控音色克隆」排行榜
中位列开源模型第一。仅凭参考音频即可克隆，给出文字稿可以提升一致度但不是必需。
四个安装共用同一份权重：克隆、声音设计、多语种（克隆音色但说德/西/法/韩/日）和
内置音色。FST 文本正则需要 `pynini`（仅 conda 提供），缺失时自动跳过。长文本按
约 64 个语义单位分段，拼接前会做响度对齐；普通句子一次生成，不会出现接缝。同一
文本与音色的输出是确定的（使用上游默认种子 1895）。

**Chatterbox** —— Resemble AI 的 0.5B 多语种克隆模型：克隆一段参考音频即可说
23 种语言，不需要文字稿。默认中文，可在引擎参数中选择目标语言。偶尔会在正文结束
后继续生成几秒低电平乱语；引擎会按整段音频的响度裁掉这类长尾，保留 0.3 秒余量。

**IndexTTS-2** —— bilibili 的中英文零样本克隆模型：GPT 式 token 模型以参考音频
（截取前 15 秒）为条件，流匹配声码器输出 22.05 kHz 音频。长文本由模型内部在
句末切成若干段，段与段之间插入约 0.2 秒静音后拼接（audio.cpp 的
`interval_silence_ms`），因此不会出现请求过长导致的退化。不使用文字稿。它运行
在与 dots.tts、CosyVoice3、VoxCPM2 共用的 audio.cpp 原生运行时上，不安装 Python
环境。文本语言自动判断（含汉字按中文，否则按英文），也可逐次指定；Q8_0 包为
3.6 GB，需要更高精度时可用 `INDEXTTS_PACKAGE` 改装 f16 或原始精度包。解码默认
用束搜索，在引擎参数里改成贪心可以快约 25%，读出的文字不变。它和其他 audio.cpp
引擎一样运行在常驻服务里，只有重启后的第一个请求才需要加载 3.6 GB 权重。
M4 Pro 上 Q8_0 检查点实测 RTF 1.47，加载后内存约 4.1 GB（见「速度」）。

**MOSS-TTS-Delay** —— 多语言零样本 TTS / 克隆模型，由原生 llama.cpp 二进制作
推理，运行时无需 Python。安装脚本直接下载预编译运行时（其他平台或设置
`MOSS_RUNTIME_BUILD=1` 时才回退到本地编译），并一次性把音频 tokenizer
转成 GGUF；权重来自 ModelScope，无需登录 Hugging Face。克隆可选。引擎会把长文本
拆成按句切分的片段合成，因为解码器在超长输入下会退化。

该模型只在 macOS（Metal）与 Linux（CPU）上提供。预编译的 Windows 运行时没有 GPU
后端，而且每隔几次运行就会破坏宿主堆内存，因此模型目录不再在 Windows 上提供它。
运行时的 `-ngl` 可以把层卸载到自编译的 CUDA 版本，但在钉住的版本上，所有触碰 GPU
的运行都崩溃了（见「速度」），所以也没有 GPU 这条退路。

**ACE-Step 1.5 Turbo** —— 运行在共享 audio.cpp 运行时上的音乐生成模型。
音乐页把风格描述作为 `text`，歌词作为可选的 `lyrics`；歌词留空即生成纯音乐。
`duration_sec` 请求歌曲长度（规划器可能提前结束），Turbo 的 `num_steps`
最多 8 步，`guidance_scale` 会被 Turbo 检查点忽略。输出为 48 kHz 立体声。

同一个模型也能编辑现成歌曲：在音乐页选择路由并上传源音乐。`cover`（及
`cover-nofsq`）用新风格重新演唱，`repaint` 重绘指定时间段（`repainting_start` /
`repainting_end`、`repaint_mode`、`repaint_strength`），`complete` 补全缺失段落，
`lego` / `extract` 按 `track_name` 生成或提取单条音轨。除 `text2music` 外，所有
路由都需要上传源音乐；页面会隐藏当前路由用不到的控件。如果某个检查点只
支持部分路由，可在清单的 `parameters` 中为 `task_route` 声明一个只包含受支持
取值的条目，音乐页就只显示这些路由。

建议 12 GB 以上显存。8 GB 显卡可走 CPU/offload；安装时设置
`ACE_STEP_QUANT=q8_0` 可把下载减半，但量化后的 planner 偶尔会采样失败，
BF16 是更稳妥的默认值。

**许可证与默认音乐模型** —— 每个音乐模型都会把自己的许可证带到「模型」页与
音乐页的引擎提示中。ACE-Step 1.5 为 MIT；Stable Audio 3 使用 Stability AI
Community License（营收门槛与署名要求见模型卡）。音乐页会把商用许可排在前面，
因此安装了非商用模型时，只要还有商用模型，它就不会成为默认选项。

**ACE-Step 风格模型（LoRA）** —— audio.cpp 在加载 ACE-Step 时可以合并 DiT
LoRA 或 PEFT 适配器。安装时传入：

```bash
ACE_STEP_LORA=/path/to/style.safetensors ACE_STEP_LORA_SCALE=0.8 \
  ./scripts/download-ace-step.sh
```

安装脚本会把 `ace_step.lora` 与 `ace_step.lora_scale` 写入清单的
`session_options`。session option 在引擎启动时固定，因此适配器会作用于之后的
每次请求，直到模型被卸载；更换时重新安装（或直接编辑 `engine.json`）。

**Stable Audio 3** —— 运行在同一 audio.cpp 运行时上的文字生成音乐与音效模型，
有三个安装项：`stable-audio-music`（Small Music）、`stable-audio-sfx`（Small SFX）
和 `stable-audio-medium`。三者都使用音乐页；风格描述作为 `text`，`duration_sec`、
`num_steps`、`guidance_scale`、`negative_prompt` 与 `seed` 控制生成结果。音效版
默认生成 8 秒，音乐版默认 30 秒。

与 ACE-Step 不同，Stable Audio 通过 `audio_input_kind` 而不是命名路由来使用音频。
`init_audio` 从上传的歌曲出发（`init_noise_level` 决定允许偏离的程度），
`inpaint_audio` 重绘逗号分隔的 `inpaint_mask_start_sec` / `inpaint_mask_end_sec`
区间。选择这两种模式时页面会显示源音频卡片，否则隐藏掩码输入框。Stable Audio 3
仅支持英文，输出 44.1 kHz 立体声。商用前请查看模型卡的许可；安装脚本的说明也会
提示这一点。

**高显存音乐模型** —— 另外两个音乐引擎需要比小模型更多的内存。`yue2`
（YuE2 3B）把标题作为风格提示、歌词单独填写，并可选用思维链规划（`cot`）；
其权重为 CC BY-NC 4.0，因此只要装了商用引擎，音乐页就不会默认选它。
`minimax-music3` 必须填写歌词，支持中英文演唱，使用 MiniMax-Music3
Community License。

模型目录用 `min_memory_gb` 声明需求（YuE2 Q8_0 为 12 GB，MiniMax Q4_0 为
16 GB）。内存不足时「模型」页会显示需求并禁用安装；判断依据是物理内存总量，
在 Apple Silicon 上即统一内存，在 CUDA 机器上通常不低于显存。读不到总量时会
跳过该限制，而不是阻止安装。

HeartMuLa 经评估后不提供：audio.cpp 没有对应 family，且约 25 GB 的峰值不适合
共享运行时。ACE-Step、Stable Audio、YuE2 与 MiniMax Music 3 已覆盖音乐与音效
范围，无需额外的 Python 栈。

**Seed-VC** —— 运行在共享 audio.cpp 运行时上的零样本变声模型。它把一段现成录音
换成声音库里的目标音色，同时保留原本的说话内容与节奏；「变声」页接收源音频和已保存
的声音。只需源音频和 3–10 秒的目标参考音，因此模型听过的语言都能转换。转换作为
后台任务运行，长音频即使刷新页面也能继续完成。

页面上的控件（`route`、`num_inference_steps`、`intelligibility_guidance_scale`、
`similarity_guidance_scale`、`seed`）来自模型自带的 `model_spec.json`，清单通过
`audio_cpp.spec` 指向该文件。`v2_vc` 是推荐的语音路线，`v1_*` 路线用不同的声码器
换取不同音质，`v1_svc` 用于歌声转换。默认下载 Q8_0；`SEEDVC_QUANT=f16` 保留更多
细节，约 3.6 GB。

**SenseVoice** —— 轻快的本地语音识别，覆盖中英日韩粤，带标点和数字归一化。安装
后，录音或上传的参考音频会自动转写并填入文字稿栏。

**FireRedASR2 CTC** —— 轻快的准确率优先替代模型：中英 + 20 多种中文方言，在嘈杂
或口音重的音频上明显更准。它返回词级时间轴（SRT/WebVTT 仍可用），但不带标点，
速度也比 SenseVoice 慢。安装命令：`./scripts/download-stt-firered.sh`。

**FireRedASR2 AED** —— CTC 版本的注意力结构兄弟模型：语言覆盖相同，普通话准确率
是四者中最高的，但速度最慢、体积也最大（约 799 MB）。它不返回词级时间轴，字幕
时间轴改为按停顿切分；同样不带标点。安装命令：
`./scripts/download-stt-firered-aed.sh`。

**Qwen3-ASR 0.6B** —— 覆盖最广，也是这里唯一保留标点的 FireRedASR2 时代模型：
30 种语言 + 20 多种中文方言，解码器约 0.6B。相对体积而言速度很快，但占用约
837 MB，同样没有词级时间轴，字幕按停顿切分。安装命令：
`./scripts/download-stt-qwen3.sh`。

安装多个模型时，转写页可以按次选择，实时出字仍走 SenseVoice；全新配置下，
最后安装的模型是默认值。

## 发音

各引擎对多音字和生僻字的读法并不一致，同一个词换一个引擎、换一个音色都可能
读错，所以 Laverock 把发音替换分成两层：

- **设置页 → 全局发音替换**：合成页、有声书和 OpenAI 兼容 API 默认应用，
  适合生僻字、固定专名等稳定替换。
- **合成页**和**有声书每一段**的「发音替换」：只作用于这一次请求或这一段，
  适合依赖上下文的多音字。两处都有「忽略全局替换表」选项。

全局表按文本直接替换，不理解上下文，所以多音字放在全局表里风险较高：请写完整
的词或带上下文的短语（如 `都城 => dū chéng`），不要只替换单个多音字；依赖
上下文才能定音的字，最好在每次生成时用局部替换表处理。

有两种写法，可以混用：

1. 替换表，每行一条 `原文 => 替换`，以 `#` 开头的行是注释（仅限行首），
   右侧可以是同音字、同义词或带声调拼音：

   ```text
   # 生僻字和固定专名适合放全局表
   祆教 => 仙教
   都城 => dū chéng
   都城 => du1 cheng2
   ```

2. 正文内联标注：`都{dū}城`、`都城{dū chéng}很大`。标注作用于前面 N 个汉字，
   N 是拼音音节数；支持声调符号（`dū`）和数字（`du1`）。

拼音会先转成**只有一个读音**的常用同音字，再送进引擎，所以 Qwen3 这类纯文本
引擎也能强制读音。内置常用音节表覆盖约 800 个带声调音节；表里没有的音节保留
原字，此时请直接写同音字。

应用顺序是全局表在前、请求/段级表在后；同一个「原文」以局部表为准，所以局部
条目可以覆盖全局条目。替换只影响送入引擎的文本，替换结果不会出现在界面或历史
里；内联标注会在历史记录中剥离，只在编辑框里保留。多音字用同音字纠正
（`都城 => 督城` 强制「都」读 dū，不影响同段里读 dōu 的「都」）；生僻字同样
可以用同音字（`祆教 => 仙教`）。选同音字时尽量用只有一个读音的字，多音字可能
又被读成别的音；同义词替换也支持，但用得少。

没有引擎接受按请求传入的拼音或 SSML：Kokoro / ZipVoice 的 lexicon 是模型级
全局词典，无法按单条文本覆盖；IndexTTS-2 的行内拼音在当前 GGUF 权重上不生效。
所以由 Laverock 自己把拼音落成同音字。修改全局表会使所有已生成的有声书音频
失效（标记为待重新生成）；修改某一段的替换表只使该段失效。

## 速度

测试机：MacBook Pro，Apple M4 Pro（14 核 CPU，10 性能核 + 4 效率核，20 核
GPU），48 GB 统一内存，macOS 27.0.1。

| 引擎 | RTF | 固定开销 | 生成 10 秒语音 |
| --- | --- | --- | --- |
| LongCat-AudioDiT 1B | 0.17 | 8.6 s | 10.3 s |
| ZipVoice | 0.17 | 0.9 s | 2.6 s |
| CosyVoice3 | 0.30 | 0.6 s | 3.6 s |
| MOSS-TTS | 0.33 | 2.4 s | 5.7 s |
| VoxCPM2 | 0.62 | 0.0 s | 6.2 s |
| Kokoro-82M | 0.64 | 0.7 s | 7.0 s |
| Ming 3.0 声音设计 | 0.98 | 4.0 s | 13.8 s |
| Ming 3.0 多语种 | 0.99 | 3.8 s | 13.6 s |
| Ming 3.0 内置音色 | 0.99 | 3.7 s | 13.6 s |
| Ming 3.0 克隆 | 1.00 | 3.8 s | 13.8 s |
| dots.tts SOAR | 1.39 | 0.0 s | 13.7 s |
| IndexTTS-2 Q8_0 | 1.47 | 1.1 s | 15.8 s |
| Chatterbox | 3.88 | 9.8 s | 48.6 s |

RTF 是生成耗时除以音频时长，小于 1 表示快于实时。固定开销是请求在产出第一个
采样之前花掉的时间——启动引擎进程、读取参考音频，以及不保留状态的引擎每次
重新加载权重的时间。因此单次请求耗时约为「固定开销 + RTF × 音频时长」，第三列
就是按 10 秒语音算出来的结果。固定开销大而 RTF 低的引擎（LongCat、CosyVoice3）
适合读长文，只说一句话则很浪费。

五个 audio.cpp 引擎（Qwen3-TTS、dots、CosyVoice3、VoxCPM2、IndexTTS-2）现在共用一个常驻
的 `audiocpp_server` 进程，首次使用时启动、之后模型常驻，表中的固定开销是热态
数据。应用刚启动后的第一个请求、以及闲置 15 分钟（服务会释放权重）之后的下一个
请求，要额外付一次约 3–11 秒的加载时间。

测试方法：通过本机回环调用服务端接口，用两段中文——一句约生成 2 秒语音，一段
约生成 10–13 秒。每个引擎先发一次预热请求并丢弃，然后短句与长段交替请求至少
两轮，拟合 `T = 固定开销 + RTF × 时长`；每个引擎都从新启动的服务端测起。
MOSS-TTS 与 Ming 声音设计多测了几个点并改用中位数斜率（最小二乘会被单次卡顿
拖偏）。请求串行执行，机器上只有重启后还在补索引的 Spotlight，因此 10% 以内
的差异可以视作噪声。Chatterbox 这一行最粗略：同一段长文一次生成 11 秒、一次
19 秒，RTF 是几次彼此不太一致的运行的中位数。

### Windows 台式机实测

测试机：Intel Core i7-3770K（4 核 8 线程），32 GB 内存，NVIDIA GeForce
RTX 3060 Ti（8 GB 显存），Windows 10 Pro 22H2。

| 引擎 | RTF | 固定开销 | 生成 10 秒语音 |
| --- | --- | --- | --- |
| LongCat-AudioDiT 1B | 0.00 | 40.3 s | 40.3 s |
| CosyVoice3 | 0.18 | 0.6 s | 2.3 s |
| VoxCPM2 | 0.30 | 0.2 s | 3.2 s |
| IndexTTS-2 Q8_0 | 0.60 | 1.0 s | 7.0 s |
| dots.tts SOAR | 0.62 | 0.5 s | 6.7 s |
| Chatterbox | 2.18 | 67.1 s | 88.9 s |
| ZipVoice | 2.45 | 6.8 s | 31.2 s |
| Kokoro-82M | 3.08 | 0.6 s | 31.5 s |
| Ming 3.0 内置音色 | 4.16 | 17.7 s | 59.4 s |
| Ming 3.0 多语种 | 4.25 | 18.7 s | 61.2 s |
| Ming 3.0 声音设计 | 4.71 | 25.8 s | 73.0 s |
| Ming 3.0 克隆 | 5.15 | 24.6 s | 76.1 s |
| Qwen3-TTS 1.7B CustomVoice（audio.cpp，CUDA） | 0.25 | 6.0 s | 8.5 s |
| MOSS-TTS | — | — | — |

dots、CosyVoice3、VoxCPM2、IndexTTS-2 走 CUDA，速度与 M4 Pro 持平甚至更快——
dots 0.62 对 1.39，CosyVoice3 0.18 对 0.30，VoxCPM2 0.30 对 0.62，IndexTTS-2
0.60 对 1.47——常驻后的固定开销都在 1 秒以内。ONNX 引擎比 M4 Pro 慢 4–14 倍，
因为这颗 CPU 是 2012 年的四核、没有 AVX2；ZipVoice 6.8 秒的固定开销主要是用它
编码参考音频。Ming 同样慢 4–5 倍：它的自回归循环受单核 CPU 速度限制，而不是
GPU。

LongCat 显示 0.00 是因为无论文本多长，每次请求都要 40 秒左右——5 秒和 17.6
秒的语音都在约 40 秒内完成——拟合只能看到每次请求的固定成本，即新起 Python
进程重新加载权重；在 3060 Ti 上生成本身远快于实时，但时长项落在加载噪声
之下。

MOSS-TTS 在这台机器上无法测速：预编译的 Windows 运行时没有 CUDA 后端（每层
都分配到 CPU），并且每隔几次运行就会在二进制内部以 0xC0000374（堆损坏）或
0xC0000409 崩溃。它偶尔也能完成——经引擎的一次请求在 171.8 秒后返回了 0.64 秒
音频（含模型加载）——但这样的崩溃率让计时拟合没有意义。引擎现在会对崩溃的进程
最多重试三次；在此之前，Windows 上的重试从未生效，因为崩溃表现为退出码而不是
信号。

同一运行时的 CUDA 构建（CUDA 13.3，arch 86）确实会用 GPU——层和 KV cache 都上了
`CUDA0`——但所有触碰 GPU 的运行都崩溃了：`-ngl -1` 5 次全崩，关闭 CUDA graph
3 次全崩，部分卸载 `-ngl 20` 3 次全崩；而 `-ngl 0` 三次里成功两次。因此模型目录
不再在 Windows 上提供 MOSS-TTS。

即使换用 CUDA 构建，ONNX 引擎仍然跑在 CPU 上：发布模型都是 INT8 导出，
ONNX Runtime 的 CUDA 后端没有对应的量化算子实现，所以 INT8 Kokoro 两种构建
都是 6.3 秒，显存占用始终不变。作为对照，同一模型的 fp32 导出用 GPU 生成
9.6 秒语音只要 1.5 秒，四个 CPU 线程则需要 10.2 秒——GPU 通路本身可用，只是
INT8 模型没有可加速的算子。上表 Kokoro 一行仍是 INT8 的数字。现在 Kokoro
会在这类机器上安装并优先使用 fp32 导出，而且即使不用 GPU，它在这颗 CPU 上也更
快：没有 AVX2 时 INT8 算子退化为标量实现，同一段文字热身后耗时 6.2 秒，INT8
为 14.8 秒。该运行时的构建方法见
[开发文档](development.zh-CN.md#onnx-用-gpu)。

8 GB 显存一次只放得下一个 audio.cpp 模型。让 dots、VoxCPM2、CosyVoice3
同时常驻（约 6.2 + 6.5 + 3.3 GB）时，CosyVoice3 服务在第二次请求时崩溃，
所以上表每一行都是对着新启动的服务端测的。现在应用
在另一个引擎开始合成时会先停掉上一个引擎的常驻服务（从 dots 切到 VoxCPM2
实测释放约 800 MB 显存），同一时间只有一个模型常驻；测速仍按每个引擎各起
一个服务进程进行，让每个引擎都承担相同的启动开销。因此 audio.cpp 那几行是
「热」数据：切回某个引擎时要重新付出模型加载时间——dots 冷启动 44.5 秒，
服务已在运行时只要 11.1 秒。方法同上，只是 LongCat 额外测了三种长度
（5、12.5、17.6 秒语音），因为两点的拟合斜率是负的。

## 环境要求

| 功能 | 要求 |
| --- | --- |
| ONNX 引擎（ZipVoice、Kokoro、SenseVoice） | 除应用外无额外要求 |
| audio.cpp 引擎（Qwen3-TTS、dots、CosyVoice、VoxCPM2、IndexTTS-2、ACE-Step、Stable Audio、YuE2、MiniMax Music 3、Seed-VC） | 下载预编译 CLI 与常驻服务 |
| ACE-Step 音乐 | 建议 12 GB 以上显存；8 GB 显卡使用 CPU/offload |
| Stable Audio 3 | 小模型在 8 GB 显存上即可运行；Medium 约需两倍内存 |
| YuE2 3B / MiniMax Music 3 | 12 GB / 16 GB 物理内存；不足时「模型」页禁用安装 |
| Python 引擎（LongCat、Ming、Chatterbox） | Python 3.10–3.12；脚本自动创建隔离 venv |
| MOSS-TTS | 仅 macOS/Linux（Windows 上不提供）；下载预编译运行时；一次性转换分词器需要 Python 3 |
| Windows 上应用内安装 | 首次安装自动下载便携 Git 运行库（约 70 MB），无需手动安装 Git |

需要 Python 的引擎各自运行在独立 venv 中，绝不把代码加载进核心进程。

## 鸣谢

ZipVoice 模型权重为 Apache-2.0，由
[k2-fsa/ZipVoice](https://github.com/k2-fsa/ZipVoice) 发布、
[sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx) 打包。

Kokoro-82M 权重为 Apache-2.0，由 [hexgrad/Kokoro-82M](https://huggingface.co/hexgrad/Kokoro-82M)
发布；ONNX 导出与打包来自 sherpa-onnx。

VoxCPM2 由 [OpenBMB](https://github.com/OpenBMB/VoxCPM) 以 Apache-2.0 发布；
GGUF 导出与原生运行时来自
[audio.cpp](https://github.com/0xShug0/audio.cpp)。

LongCat-AudioDiT 代码与权重为 MIT，由
[meituan-longcat/LongCat-AudioDiT](https://github.com/meituan-longcat/LongCat-AudioDiT)
发布；UMT5 分词器来自 `google/umt5-base`。

CosyVoice3 代码与检查点为 Apache-2.0，由
[FunAudioLLM/CosyVoice](https://github.com/QwenAudio/CosyVoice) 发布；
GGUF 导出同样来自 audio.cpp。

dots.tts 代码与检查点为 Apache-2.0，由
[studio-dots-ai/dots.tts](https://github.com/studio-dots-ai/dots.tts) 发布。
权重保留其 Apache-2.0 许可，运行时二进制以未修改形式再分发。

Qwen3-TTS 由 [QwenLM](https://github.com/QwenLM) 以 Apache-2.0 发布。

Ming-3.0-tts 由蚂蚁集团发布；许可条款见其模型卡片。

Chatterbox 由 [Resemble AI](https://github.com/resemble-ai/chatterbox) 以 MIT
发布。

IndexTTS-2 由 [bilibili](https://github.com/index-tts/index-tts) 以 bilibili
Model Use License 发布：可免费使用；月活超过 1 亿或年收入超过 10 亿元人民币需
另行申请授权，且不得用于改进其他 AI 模型。GGUF 导出与原生运行时来自 audio.cpp。

MOSS-TTS-Delay 由 [OpenMOSS](https://github.com/OpenMOSS) 以 Apache-2.0 发布；
原生运行时由 OpenMOSS 的 llama.cpp 分支构建。

SenseVoice 由 FunAudioLLM 以 MIT 发布，并由 sherpa-onnx 打包。

FireRedASR2（CTC 与 AED）由
[FireRedTeam](https://github.com/FireRedTeam/FireRedASR2S) 以 Apache-2.0 发布。

Qwen3-ASR 由 [QwenLM](https://github.com/QwenLM/Qwen3-ASR) 以 Apache-2.0 发布。
