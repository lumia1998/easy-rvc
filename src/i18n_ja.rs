//! Japanese (`日本語`) localization table for all Easy-RVC UI strings.

pub(crate) fn ja_lookup(en: &'static str) -> &'static str {
    match en {
        // Soundpad output modes
        "Speakers & Mic" => "スピーカーとマイク",
        "Speakers Only" => "スピーカーのみ",
        "Mic Only" => "マイクのみ",
        "Both you and your mic hear it (speakers and virtual mic)" => {
            "自分にも相手にも聞こえます（スピーカーと仮想マイクへ同時出力）"
        }
        "Only you hear it (local preview, no AI runtime required)" => {
            "自分だけに聞こえます（ローカル試聴・AI環境不要）"
        }
        "Only sent to your virtual mic (muted on local speakers)" => {
            "相手だけに聞こえます（仮想マイクのみ出力・手元ミュート）"
        }

        // Actions & notices
        "The new microphone will be used the next time you start voice changing." => {
            "次回ボイスチェンジ開始時に新しいマイクへ切り替わります。"
        }
        "Stop voice changing before running the local microphone test." => {
            "マイクテストを行う前に、リアルタイム変声を停止してください。"
        }
        "No physical microphone detected. Check your device connection." => {
            "利用可能な物理マイクが見つかりません。接続を確認してください。"
        }
        "Search voice models..." => "音声モデルを検索...",
        "Restored default settings." => "デフォルト設定に戻しました。",
        "VB-CABLE driver is installed, but no active capture endpoint is visible (disabled, Remote Desktop audio, or pending reboot). Enable or reboot and click Refresh." => {
            "VB-CABLE ドライバはインストール済みですが、有効な録音デバイスが見つかりません（無効化・リモートデスクトップ音声・再起動待ちの可能性があります）。有効化または再起動後に「更新」を押してください。"
        }
        "VB-CABLE not detected. Install the virtual audio driver first." => {
            "仮想マイク（VB-CABLE）が見つかりません。先にドライバをインストールしてください。"
        }
        "VB-CABLE is ready, but no physical microphone was detected. Connect or enable a microphone and refresh." => {
            "VB-CABLE は準備完了ですが、物理マイクが見つかりません。マイクを接続または有効にして「更新」を押してください。"
        }
        "Microphone and VB-CABLE are both ready. Go to Voice Changer and click Start." => {
            "マイクと VB-CABLE の準備が完了しました。ホームから変声を開始できます。"
        }
        "Voice changing stopped because the active model file is missing. Select another voice to continue." => {
            "使用中のモデルファイルが見つからないため変声を停止しました。別のモデルを選択してください。"
        }
        "The previously selected voice is missing. Select a model to continue." => {
            "前回選択したモデルが見つかりません。別のモデルを選択してください。"
        }
        "No .pth models found, but archive files (.zip/.7z/.rar) were detected. Extract the .pth files first, then click Refresh." => {
            ".pth モデルは見つかりませんでしたが、圧縮ファイル（.zip/.7z/.rar）を検出しました。展開してから「更新」を押してください。"
        }
        "No .pth models were found in this folder. Place extracted .pth files here or choose another folder." => {
            "このフォルダに .pth モデルが見つかりません。展開済みの .pth ファイルを配置するか、別のフォルダを選択してください。"
        }
        "Select Voice Models Folder" => "音声モデルフォルダを選択",
        "Select Soundpad Folder" => "効果音フォルダを選択",
        "Select Runtime Storage Folder" => "ランタイムの保存先フォルダを選択",
        "VB-CABLE detected. Restart Windows if the driver installer requested it." => {
            "VB-CABLE を検出しました。インストーラから再起動を求められた場合は Windows を再起動してください。"
        }
        "Follow the driver installer's restart prompt. Easy-RVC checks again on launch." => {
            "ドライバインストーラの案内に従って Windows を再起動してください。次回起動時に自動で再検出します。"
        }
        "VB-CABLE setup did not finish." => "VB-CABLE のセットアップが完了しませんでした。",
        "Use a modifier combo (e.g. Ctrl+Alt+M, Ctrl+Shift+V) or F1–F12 so normal typing isn't intercepted." => {
            "通常の文字入力を妨げないよう、修飾キーの組み合わせ（Ctrl+Alt+M 等）または F1–F12 を指定してください。"
        }
        "That shortcut is already assigned to the other action. Pick a different key." => {
            "そのショートカットは別の操作に割り当て済みです。別のキーを選んでください。"
        }
        "That shortcut conflicts with the Soundpad 1–9 modifier. Pick another combo or change the Soundpad modifier below." => {
            "効果音パッド 1–9 の修飾キーと競合しています。別のキーを選ぶか、下の修飾キーを変更してください。"
        }
        "Restored default shortcuts." => "ショートカットを初期設定に戻しました。",
        "Audio engine exited unexpectedly." => {
            "オーディオエンジンが予期せず終了しました。ログを確認してください。"
        }

        // Banner buttons & appearance
        "Set Up Runtime" => "ランタイム設定",
        "Check VB-CABLE" => "VB-CABLE を確認",
        "Open Folder Settings" => "フォルダ設定へ",
        "Open Settings" => "設定を開く",
        "View Logs" => "ログを見る",
        "Dismiss Notice" => "通知を閉じる",
        "Color Scheme" => "カラーテーマ",
        "Brightness Mode" => "外観モード",
        "System" => "システム",
        "Light" => "ライト",
        "Dark" => "ダーク",
        "Language" => "表示言語",
        "Auto" => "自動",
        "When Closing Window" => "ウィンドウを閉じる時",
        "Ask" => "毎回確認",
        "Tray" => "トレイへ格納",
        "Exit" => "終了",
        "Appearance, Palette & Close" => "外観・配色・終了動作",
        "Color Palette" => "カラーテーマ",

        // Sidebar & telemetry
        "Voice Changer" => "ボイスチェンジャー",
        "Soundpad" => "サウンドパッド",
        "Settings" => "設定",
        "Expand Sidebar" => "サイドバーを展開",
        "Collapse Sidebar" => "サイドバーを折りたたむ",
        "Virtual Mic Ready" => "仮想マイク準備完了",
        "VB-CABLE Inactive" => "VB-CABLE 未有効",
        "Install VB-CABLE" => "VB-CABLE を導入",
        "No Model" => "モデル未選択",
        "VRAM ..." => "VRAM 読込中",
        "Model 0M" => "モデル 0M",
        "VRAM --" => "VRAM --",
        "Starting" => "起動中",
        "Loading" => "読込中",
        "Warming" => "ウォームアップ中",
        "Ready" => "準備完了",
        "Engine Error (Logs)" => "エンジンエラー（ログ）",
        "Engine Exited (Logs)" => "エンジン終了（ログ）",
        "Scanning Disks" => "ドライブ検索中",
        "Checking Local" => "ローカル環境確認中",
        "Installing Deps" => "依存導入中",
        "Install Deps" => "依存未導入",
        "Idle" => "待機中",

        // Close dialog
        "GPU runtime dependencies are currently installing. Minimize to tray to let installation finish, or exit to cancel it." => {
            "GPU 推論ランタイムをインストール中です。トレイに格納するとバックグラウンドで継続し、終了すると中断されます。"
        }
        "Voice changing is active. Minimize to the tray to keep running, or exit and restore your microphone?" => {
            "リアルタイム変声が動作中です。トレイに格納して継続しますか？それとも終了してマイクを元に戻しますか？"
        }
        "Scanning local directories for a GPU runtime. Minimize to tray to finish in the background, or exit now." => {
            "ローカルの GPU 環境を検索中です。トレイに格納してバックグラウンドで完了させるか、終了できます。"
        }
        "Local microphone test is active. Minimizing to tray or exiting will stop the test automatically." => {
            "マイクテストを実行中です。トレイへの格納または終了を行うと自動的に停止します。"
        }
        "Easy-RVC is currently idle. Minimize to the system tray for quick access, or exit now?" => {
            "現在待機中です。すぐ呼び出せるようトレイに格納しますか？それとも終了しますか？"
        }
        "Close Window" => "ウィンドウを閉じる",
        "Remember my choice" => "この選択を記憶し、次回から確認しない",
        "Cancel" => "キャンセル",
        "Minimize to Tray" => "トレイに格納",

        // Controller errors & notices
        "Voice changer stopped." => "ボイスチェンジャーを停止しました。",
        "Scanning local directories and disks for CUDA / ROCm PyTorch. Please wait." => {
            "ローカルの CUDA / ROCm 環境を検索しています。しばらくお待ちください。"
        }
        "Installing voice inference dependencies. Please wait." => {
            "変声推論の依存パッケージをインストール中です。しばらくお待ちください。"
        }
        "No local CUDA / ROCm PyTorch found. Open Settings → Runtime to install dependencies." => {
            "ローカルに CUDA / ROCm PyTorch が見つかりません。「設定 → ランタイム」からインストールしてください。"
        }
        "No voice model selected. Add and select a model before starting the voice changer." => {
            "音声モデルが選択されていません。モデルを追加・選択してから開始してください。"
        }
        "Install VB-CABLE first to route audio to the virtual microphone." => {
            "仮想マイクへ出力するには、先に VB-CABLE ドライバをインストールしてください。"
        }
        "CABLE Output not found. Check virtual audio driver settings." => {
            "仮想マイク（CABLE Output）が見つかりません。VB-CABLE の状態を確認してください。"
        }
        "No physical microphone found." => "物理マイクが見つかりません。接続を確認してください。",
        "Audio device disconnected. Check the connection or select a microphone." => "音声デバイスが切断されました。接続を確認するか、マイクを選び直してください。",
        "Sending clips to the virtual microphone requires GPU runtime setup. Switch to Speakers Only for local preview." => {
            "仮想マイクへの送信には GPU ランタイムが必要です。ローカル試聴のみの場合は「スピーカーのみ」へ切り替えてください。"
        }
        "Currently in Speakers Only mode. To route this app's audio to teammates, switch Play to above to Speakers & Mic or Mic Only first." => {
            "現在は「スピーカーのみ」モードです。通話相手へアプリ音声を送るには、上の出力先を「スピーカーとマイク」または「マイクのみ」へ切り替えてください。"
        }
        "CABLE Output not found. Check Windows Sound settings." => {
            "仮想マイク（CABLE Output）が見つかりません。Windows のサウンド設定を確認してください。"
        }
        "The app kept playing on its speakers. Re-select its output device in the app and try again." => {
            "対象アプリがスピーカー再生のままになっています。アプリ内で出力デバイスを選び直して再試行してください。"
        }

        // Engine logs & engine settings
        "Engine Diagnostic Logs" => "エンジン診断ログ",
        "Close" => "閉じる",
        "Copy Logs" => "ログをコピー",
        "Copied recent engine logs to clipboard" => "最新のエンジンログをクリップボードにコピーしました",
        "Reload Voice" => "変声を再読み込み",
        "Fast 160ms preset: lowest latency for gaming and live banter; requires a faster GPU." => {
            "高速 160ms（処理間隔プリセット）：最小遅延でゲーム通話に最適。高性能な GPU が必要です。"
        }
        "Balanced 280ms preset: best balance of latency and voice quality for daily chat and streaming." => {
            "標準 280ms（処理間隔プリセット）：遅延と音質のバランスが良く、普段の通話や配信に最適（推奨）。"
        }
        "Quality 440ms preset: longer processing window for smoother, more natural tone in recordings." => {
            "高音質 440ms（処理間隔プリセット）：より滑らかで自然な発声。録音や音質重視の場面向け。"
        }
        "Pitch Algorithm" => "ピッチ抽出アルゴリズム",
        "FCPE (Fast)" => "FCPE（低遅延）",
        "RMVPE (Singing)" => "RMVPE（歌唱向け）",
        "FCPE is faster with lower VRAM usage for live voice chat." => {
            "FCPE は高速かつ低 VRAM で、リアルタイム通話・ゲーム配信に最適です。"
        }
        "RMVPE tracks pitch nuances better for singing and expressive speech." => {
            "RMVPE は音程追従が正確で、歌唱や抑揚の大きい発話に向いています。"
        }
        "Audio Processing Interval Presets" => "音声処理間隔プリセット",
        "Fast 160ms" => "高速 160ms",
        "Balanced 280ms" => "標準 280ms",
        "Quality 440ms" => "高音質 440ms",
        "Voice Engine & Latency" => "音声アルゴリズムと遅延",
        "Reset Defaults" => "推奨設定に戻す",
        "Voice Similarity (Index Blend)" => "声質類似度（Index 特徴ブレンド）",
        "0%" => "自然 0%",
        "50%" => "標準 50%",
        "75%" => "高精度 75%",
        "Voice Similarity" => "声質類似度",
        "This setting applies to voices with an index file." => {
            "現在のモデルには .index ファイルがありません（Index 付きモデルのみ有効）。"
        }

        // Home library & empty states
        "Voice Models" => "音声モデルライブラリ",
        "Grid View" => "グリッド表示",
        "List View" => "リスト表示",
        "Open Folder" => "フォルダを開く",
        "Refresh" => "更新",
        "Installing" => "インストール中",
        "Installing GPU inference dependencies. Voice changing unlocks once finished." => {
            "GPU 推論ランタイムをインストール中です。完了するとリアルタイム変声を利用できます。"
        }
        "View Progress" => "進捗を見る",
        "Unsupported GPU" => "非対応 GPU",
        "No supported NVIDIA/AMD GPU detected for realtime RVC. Local Soundpad preview still works." => {
            "対応する NVIDIA / AMD GPU が見つかりません。ローカルの効果音試聴は引き続き利用できます。"
        }
        "View Details" => "動作要件を見る",
        "Deps Missing" => "依存未導入",
        "No local CUDA / ROCm PyTorch runtime found. Install dependencies before starting." => {
            "ローカルに CUDA / ROCm PyTorch 環境が見つかりません。先に依存をインストールしてください。"
        }
        "Install Dependencies" => "依存をインストール",
        "VB-CABLE Missing" => "VB-CABLE 未導入",
        "VB-CABLE is not installed yet, so voice cannot be routed to the virtual microphone." => {
            "仮想マイクドライバ（VB-CABLE）が未インストールのため、仮想マイクへ出力できません。"
        }
        "All" => "すべて",
        "Root" => "ルート",
        "No Voice Models Yet" => "音声モデルがまだありません",
        "1. Download RVC voice models (unzip .zip archives first)  →  2. Put .pth files in the folder  →  3. Click Refresh" => {
            "1. RVC モデルを入手（.zip は先に展開） → 2. .pth ファイルをフォルダへ配置 → 3. 右上の「更新」をクリック"
        }
        "Get First Voice (ModelScope)" => "モデルを入手（ModelScope）",
        "HuggingFace Models" => "HuggingFace モデル集",
        "Open Models Folder" => "モデルフォルダを開く",
        "Choose Folder" => "フォルダを変更",
        "Stop Mic Test" => "マイクテスト停止",
        "Test Mic (Raw Voice)" => "マイクテスト（原音再生）",
        "No matching voice models" => "一致する音声モデルが見つかりません",
        "Show All Categories" => "すべてのカテゴリを表示",

        // Inspector panel
        "Mic Passthrough" => "原音パススルー",
        "Audio Startup Failed" => "オーディオ起動失敗",
        "Starting Audio" => "オーディオ起動中",
        "Checking Local Runtime" => "ローカル環境確認中",
        "Installing Dependencies" => "依存インストール中",
        "Dependencies Needed" => "依存インストールが必要",
        "VB-CABLE Required" => "VB-CABLE が必要",
        "No Microphone" => "マイク未検出",
        "No model selected" => "モデル未選択",
        "Monitor device: " => "モニター出力先：",
        "Monitor device unavailable" => "モニター出力先が利用不可",
        "Cancel Loading" => "読み込みを中止",
        "Stop Voice Changer" => "ボイスチェンジを停止",
        "Scanning Disks…" => "ドライブ検索中（進捗を見る）",
        "Checking Runtime…" => "ローカル環境を確認中…",
        "View Install Progress" => "インストール進捗を見る",
        "Set Up Dependencies" => "依存をインストールへ",
        "View Runtime" => "ランタイムを見る",
        "Set Up VB-CABLE" => "VB-CABLE 設定へ",
        "Check Microphone" => "マイク設定を確認",
        "Select a Voice First" => "先にモデルを選択",
        "Start Voice Changer" => "リアルタイム変声を開始",
        "No supported NVIDIA/AMD GPU detected. Click below for requirements." => {
            "対応する NVIDIA / AMD GPU が検出されませんでした。下から動作要件を確認してください。"
        }
        "Shortcut is in use by another app. Click to change in Settings." => {
            "他のアプリとショートカットが競合しています。クリックして変更できます。"
        }
        "Active Voice" => "選択中の声質モデル",
        "Unknown device" => "不明なデバイス",
        "Virtual microphone" => "仮想マイク",
        "Input: " => "入力：",
        "Engine Stopped Unexpectedly" => "エンジンが異常停止しました",
        "Reload" => "再読み込み",
        "Monitor My Voice" => "変声後の声をモニター",
        "Monitor When Active" => "開始時に自分の声を聞く",
        "Currently sent to virtual mic only. Turn on Monitor above to hear yourself (use headphones)." => {
            "現在は仮想マイクのみ出力中です。自分で聞くには上のモニターをオンにしてください（ヘッドホン推奨）。"
        }
        "Active once voice changer starts" => "変声開始後にヘッドホンへ同時出力します",
        "Silent while idle; test your mic below" => "待機中は無音です。下からマイクテストができます",
        "Guide: Same gender 0, M→F +6/+12, F→M -6/-12" => {
            "目安：同性 0、男→女 +6/+12、女→男 -6/-12"
        }
        "Voice Pitch" => "ピッチ調整",
        "Saved per model" => "モデルごとに自動保存",
        "Lower Pitch" => "ピッチを下げる",
        "Raise Pitch" => "ピッチを上げる",
        "Noise Gate & VAD" => "ノイズゲート / VAD",
        "Voice Only" => "音声のみ通す",
        "Input -- dB" => "入力 -- dB",
        "Microphone Noise Gate" => "マイク音量しきい値",
        "Place red line just right of idle noise" => "赤線を環境ノイズの少し右に合わせると無音になります",

        // Mic settings
        "No microphone detected" => "利用可能なマイクが見つかりません",
        "VB-CABLE Installed (Inactive)" => "VB-CABLE 導入済み（現在利用不可）",
        "VB-CABLE not installed" => "VB-CABLE 未インストール",
        "Auto-follow System Default" => "Windows の既定マイクに自動追従",
        "Select Physical Input Microphone" => "入力する物理マイクを選択",
        "Microphone & VB-CABLE" => "マイクと VB-CABLE",
        "Virtual Output Ready" => "仮想出力（VB-CABLE）準備完了",
        "VB-CABLE Installed · Inactive" => "VB-CABLE 導入済み・未有効",
        "VB-CABLE Not Installed" => "VB-CABLE 未インストール",
        "Stop Test" => "テスト停止",
        "Test Microphone" => "マイクテスト",
        "Installing…" => "インストール中…",
        "Actual Input (Captures Your Voice)" => "実際の入力デバイス（あなたの声）",
        "Virtual Output (Virtual Microphone)" => "仮想出力デバイス（仮想マイク）",
        "Input level (Testing)" => "入力レベル（テスト中）",
        "Input level (Live)" => "入力レベル（稼働中）",
        "Input level" => "入力レベル",
        "Downloading the official driver. Approve the UAC prompt, then click 'Install Driver' in the popup." => {
            "公式ドライバをダウンロード中です。管理者権限（UAC）を許可し、表示された画面で「Install Driver」を押してください。"
        }
        "Quick Routing Tip" => "使い方ガイド",
        "1. Starting voice changing automatically sets the Windows default microphone." => {
            "1. 変声を開始すると Windows の既定マイクを自動で切り替えるため、多くのゲーム・通話アプリでそのまま使えます。"
        }
        "VB-CABLE driver is installed, but no active recording endpoint is visible (disabled in Windows Sound, redirected by Remote Desktop, or pending reboot). Enable it or reboot, then click Refresh." => {
            "VB-CABLE ドライバは導入済みですが、有効な録音デバイスが見当たりません（Windows サウンド設定で無効・リモートデスクトップ音声・再起動待ちの可能性）。有効化または再起動後に「更新」を押してください（再インストール不要）。"
        }
        "Virtual driver provided by VB-Audio Software (vb-audio.com)." => {
            "仮想オーディオドライバ提供元：VB-Audio Software (vb-audio.com)"
        }
        "Driver Maintenance" => "ドライバ管理",
        "Reinstall the virtual driver or clean up extra 16ch endpoints if routing misbehaves." => {
            "音声ルーティングに問題がある場合は、再インストールや不要な 16ch 端点の非表示化を行えます。"
        }
        "Clean Up Names" => "名称整理 / 16ch 非表示",
        "Reinstall Driver" => "ドライバを再インストール",

        // Runtime settings & wizard
        "Runtime storage" => "ランタイム保存先",
        "Download mirror" => "ダウンロードミラー",
        "China Mirrors" => "中国ミラー",
        "Official" => "公式ソース",
        "China mirrors active (NJU PyTorch / Aliyun PyPI / HF-Mirror) with automatic official fallback" => {
            "中国高速ミラー有効（NJU PyTorch / Aliyun PyPI / HF-Mirror・障害時は公式へ自動切替）"
        }
        "Using official sources with automatic mirror fallback" => {
            "公式ソースを使用（通信エラー時は予備ミラーへ自動切替）"
        }
        "Change" => "変更",
        "Not Installed" => "未導入",
        "Setup Failed" => "セットアップ失敗",
        "Cancelled" => "キャンセル済み",
        "Never installed Python / PyTorch before? Click Skip Search, then start installation manually." => {
            "過去に Python / PyTorch を入れたことがない場合は、右上の「検索をスキップ」から手動インストールへ進めます。"
        }
        "Skip Search" => "検索をスキップ",
        "Reusable Python found" => "再利用できる Python が見つかりました",
        "Missing packages will be installed in a separate environment." => "不足しているパッケージは、元の環境を変更せずに別の環境にインストールします。",
        "Reuse now" => "今すぐ再利用",
        "Cancel Installation" => "インストール中止",
        "Local search skipped. Click below to install dependencies, or click Rescan to search again." => {
            "ローカル検索をスキップしました。下のボタンから依存をインストールするか、「再スキャン」で再度検索できます。"
        }
        "Checked common local directories (including uv) and scanned local drives, but no usable CUDA / ROCm PyTorch runtime was found. Click below to install dependencies." => {
            "一般的なディレクトリ（uv 含む）およびローカルドライブを検索しましたが、利用可能な CUDA / ROCm PyTorch が見つかりませんでした。下のボタンからインストールしてください。"
        }
        "No compatible GPU runtime" => "対応する GPU 推論環境がありません",
        "Retry Install" => "再インストール",
        "Rescan" => "再スキャン",
        "Voice Runtime" => "変声ランタイム環境",

        // Settings tabs & folders & hotkeys
        "Folders" => "フォルダ",
        "Runtime" => "ランタイム",
        "Engine" => "エンジンと遅延",
        "Microphone" => "マイク",
        "Hotkeys" => "ショートカット",
        "Appearance" => "外観・言語",
        "Preferences" => "環境設定",
        "Model & Sound Folders" => "モデルと効果音のフォルダ",
        "Open" => "開く",
        "Browse" => "変更",
        "Model Repositories:" => "おすすめモデル配布先：",
        "ModelScope RVC Collection" => "ModelScope RVC モデル集",
        "HuggingFace RVC Models" => "HuggingFace RVC モデル集",
        "Disabled" => "未設定",
        "Press new shortcut… (Esc to cancel)" => "新しいキーを押してください…（Esc で中止）",
        "Clear" => "クリア",
        "Toggle Voice Changer" => "リアルタイム変声のオン / オフ",
        "Global shortcut that works in fullscreen games and from the tray." => {
            "フルスクリーンゲーム中やトレイ格納時にも効くグローバルショートカットです。"
        }
        "Stop Soundpad Playback" => "効果音の再生を停止",
        "Immediately stops any playing Soundpad clip or app audio." => {
            "再生中のローカル効果音やアプリ音声を即座に停止します。"
        }
        "Global Shortcuts" => "グローバルショートカット",
        "Click Change and press any key combo (Ctrl/Alt/Shift + key, or F1–F12). Changes apply immediately." => {
            "「変更」を押して任意のキー組み合わせ（Ctrl/Alt/Shift + キー、または F1–F12）を入力すると即時反映されます。"
        }
        "Soundpad Slots 1–9 Modifier" => "効果音スロット 1–9 の修飾キー",
        "Press the selected modifier + 1..9 anywhere to trigger the first 9 clips." => {
            "選択した修飾キー + 数字 1〜9 で、最初の 9 個の効果音をどこからでも再生できます。"
        }

        // First-run setup wizard
        "First-Run Environment Setup" => "初回環境チェックとセットアップ",
        "Close Setup" => "ウィザードを閉じる",
        "GPU Inference Dependencies (PyTorch CUDA / ROCm)" => {
            "GPU 推論ランタイム（PyTorch CUDA / ROCm）"
        }
        "Virtual Microphone Driver (VB-CABLE)" => "仮想マイクドライバ（VB-CABLE）",
        "Installed · Inactive" => "導入済み・未有効",
        "Missing" => "未導入",
        "Check" => "再確認",
        "Working…" => "処理中…",
        "Manage Driver" => "ドライバ管理",
        "Install Driver" => "ドライバ導入",
        "Virtual cable detected and ready for automatic mic routing" => {
            "仮想マイクドライバを検出しました。変声開始時に自動で切り替わります。"
        }
        "VB-CABLE driver is installed, but no active endpoint is visible (disabled in Windows Sound, redirected by Remote Desktop, or pending reboot). Enable or restart, then click Check." => {
            "VB-CABLE ドライバは導入済みですが、有効な録音デバイスが見つかりません（無効化・リモートデスクトップ音声・再起動待ちの可能性）。有効化または再起動後に「再確認」を押してください。"
        }
        "Routes transformed voice to a virtual microphone for games and voice apps" => {
            "変声後の音声をゲーム・通話・配信アプリ用の仮想マイクへ出力します"
        }
        "Downloading the official driver. Approve the Windows UAC prompt, then click 'Install Driver' in the popup." => {
            "公式ドライバをダウンロード中です。Windows の管理者権限を許可し、ポップアップで「Install Driver」を押してください。"
        }
        "Start Using Easy-RVC" => "Easy-RVC を始める",
        "Back to Main Window" => "メイン画面へ戻る",

        // Soundpad
        "Stop-playback shortcut is in use by another app. Click to change." => {
            "再生停止ショートカットが他のアプリと競合しています。クリックして変更できます。"
        }
        "Slot Hotkeys In Use" => "効果音キー競合あり",
        "Some Soundpad 1–9 hotkeys are in use. Click to change modifier." => {
            "一部の効果音 1–9 ショートカットが競合しています。クリックして修飾キーを変更できます。"
        }
        "Folder" => "フォルダ",
        "Default Sounds" => "既定効果音",
        "Downloading" => "ダウンロード中",
        "Select an existing python.exe" => "既存の python.exe を選択",
        "Reused Python and missing packages" => "再利用する Python と不足パッケージ",
        "Click Default Sounds again to retry." => "既定効果音をもう一度押して再試行してください。",
        "Downloading default sound effects…" => "既定効果音をダウンロードしています…",
        "Could not download the default sounds." => "既定効果音をダウンロードできませんでした。",
        "Get Default Sounds" => "既定効果音を取得",
        "Stop" => "再生停止",
        "Play to" => "出力先",
        "Soundpad Volume" => "効果音ボリューム",
        "In Microphone Only mode, app audio routes directly to the virtual mic. Adjust volume inside the target app." => {
            "「マイクのみ」モードではアプリ音声が仮想マイクへ直結されます。音量は対象アプリ側で調整してください。"
        }
        "No Audio Clips Found" => "音声ファイルが見つかりません",
        "Supports WAV, MP3, FLAC, OGG, and M4A. Drop files in the folder and return, or click Refresh." => {
            "WAV / MP3 / FLAC / OGG / M4A に対応しています。フォルダに配置して戻るか「更新」を押してください。"
        }
        "Add More Audio Clips" => "効果音素材を追加",
        "Supports WAV, MP3, FLAC, OGG, and M4A" => {
            "WAV / MP3 / FLAC / OGG / M4A に対応（配置すると自動で読み込みます）"
        }
        "Change Folder" => "フォルダ変更",
        "Manage folder in Settings" => "設定で効果音フォルダを管理",
        "App Audio" => "アプリ音声キャプチャ",
        "Connected" => "接続済み",
        "Connecting" => "接続中",
        "Refresh Apps" => "アプリ更新",
        "Switch App" => "アプリ切替",
        "Choose App" => "アプリを選択",
        "Collapse App List" => "アプリ一覧を閉じる",
        "Connecting audio loopback..." => "アプリ音声ループバックを接続中...",
        "Disconnect" => "切断",
        "No audio apps detected. Start playback in your player or browser, then click Refresh Apps." => {
            "再生中のアプリが見つかりません。プレイヤーやブラウザで音を流してから「アプリ更新」を押してください。"
        }
        "Connected, click to reconnect" => "接続中（クリックで再接続）",
        "Playing, click to select" => "再生中（クリックして選択）",
        "Idle, click to route" => "待機中（クリックして事前接続）",
        "Active" => "接続中",
        "Live" => "再生中",

        // Model states, palette names, tray
        "Voice Changer Idle" => "変声待機中",
        "Starting the Inference Engine" => "推論エンジンを起動中",
        "Loading the Model" => "モデルを読み込み中",
        "Warming Up the Model" => "モデルをウォームアップ中",
        "Voice Changer Ready" => "変声準備完了",
        "Model Failed" => "モデル読み込み失敗",
        "Terracotta" => "テラコッタ",
        "Sage" => "セージ",
        "Amber" => "アンバー",
        "Graphite" => "グラファイト",
        "Cobalt" => "コバルト",
        "Crimson" => "クリムゾン",
        "Plum" => "プラム",
        "Show Easy-RVC" => "Easy-RVC を表示",
        "Exit (Restore Microphone)" => "終了（マイクを元に戻す）",
        "Easy-RVC Voice Changer" => "Easy-RVC ボイスチェンジャー",

        // Runtime backend & setup phases
        "NVIDIA CUDA 12.6 (Legacy)" => "NVIDIA CUDA 12.6（旧GPU対応）",
        "AMD Native ROCm 7" => "AMD ネイティブ ROCm 7",
        "Checking common local directories (including uv) for PyTorch…" => {
            "一般的なローカルディレクトリ（uv 含む）の PyTorch 環境を確認中…"
        }
        "Scanning local drives for CUDA / ROCm PyTorch…" => {
            "全ドライブから CUDA / ROCm PyTorch 環境を検索中…"
        }
        "No local CUDA / ROCm PyTorch found. Click Install Dependencies to set up." => {
            "ローカルの CUDA / ROCm PyTorch 環境が見つかりませんでした。依存関係をインストールしてください。"
        }
        "Checking the destination and free space" => "インストール先と空き容量を確認中",
        "Preparing the package manager (uv)" => "パッケージ管理ツール (uv) を準備中",
        "Preparing Python and creating the environment" => "Python を準備し仮想環境を作成中",
        "Downloading and installing PyTorch" => "PyTorch をダウンロードしてインストール中",
        "Installing audio and inference dependencies" => "音声・推論ライブラリをインストール中",
        "Testing the audio engine and inference device" => "音声エンジンと推論デバイスを検証中",
        "Cancelled. Rescan or install dependencies; cached downloads are reused." => {
            "キャンセルしました。再スキャンまたは依存インストールを実行できます（キャッシュは再利用されます）。"
        }

        // Model import, favorites, driverless preview, diagnostics, updates, clip volume
        "No .pth / .index model files or model .zip archives were found in the dropped items." => {
            "ドロップされた項目に .pth / .index またはモデル入り .zip が見つかりませんでした。"
        }
        "Select Model Files (.pth / .zip / .index)" => "モデルファイルを選択 (.pth / .zip / .index)",
        "RVC Models or ZIP" => "RVC モデル / ZIP",
        "Diagnostic report copied to clipboard." => {
            "診断レポートをクリップボードにコピーしました。不具合報告にそのまま貼り付けられます。"
        }
        "No headphones or speakers detected for local voice preview." => {
            "ローカル試聴に使えるヘッドホン・スピーカーが見つかりませんでした。"
        }
        "Copy Diagnostics" => "診断情報をコピー",
        "Import" => "インポート",
        "Favorites" => "お気に入り",
        "Drag & drop .pth / .zip model files onto this window, or click below to import or download." => {
            ".pth / .zip モデルをこのウィンドウへ直接ドラッグ＆ドロップするか、下のボタンからインポート・ダウンロードしてください。"
        }
        "Import Models (.pth / .zip)" => "モデルをインポート (.pth / .zip)",
        "Local Preview" => "ローカル試聴中",
        "Stop Local Preview" => "ローカル試聴を停止",
        "Headphones preview only (system mic untouched)" => {
            "ヘッドホン試聴のみ（システムマイクは変更しません）"
        }
        "Preview Voice Locally (No Driver)" => "ローカル試聴（ドライバ不要）",
        "Download Update" => "更新をダウンロード",
        "Checking…" => "確認中…",
        "Check Updates" => "更新を確認",
        "Download & Upgrade" => "今すぐ更新",
        "Release Page" => "リリースページ",
        "Update failed: " => "更新に失敗しました：",
        "Update check failed: " => "更新の確認に失敗しました：",
        "Could not connect to GitHub. Check your network or proxy settings and try again." => {
            "GitHub サーバーに接続できませんでした。ネットワークまたはプロキシ設定を確認してください。"
        }
        "Could not resolve GitHub host name. Check your network or DNS settings." => {
            "GitHub のドメイン名を解決できませんでした。ネットワークまたは DNS 設定を確認してください。"
        }
        "Connection to GitHub timed out. Try again later or check your proxy settings." => {
            "GitHub への接続がタイムアウトしました。時間をおいて再試行するかプロキシ設定を確認してください。"
        }
        "Network connection to GitHub was interrupted. Please try again." => {
            "GitHub との接続が中断されました。時間をおいて再試行してください。"
        }
        "Secure TLS connection to GitHub failed. Check your proxy or system clock and try again." => {
            "GitHub との安全な接続（TLS）に失敗しました。プロキシまたはシステム時刻を確認してください。"
        }
        "GitHub rate limit reached. Try again later or open the Releases page." => {
            "GitHub のアクセス制限に達しました。時間をおいて再試行するかリリースページをご確認ください。"
        }
        "Open Releases" => "リリース一覧を開く",
        "Clip Volume" => "クリップ音量",

        _ => en,
    }
}
