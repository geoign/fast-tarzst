# fast-tarzst

Windows向けの高速な `tar.zst` 作成CLIです。指定ディレクトリをtarストリームとして生成しながら、選択したZstandard圧縮レベルで直接圧縮します。tar中間ファイルは作成しません。

## 特徴

- Zstandard圧縮レベル1～19（既定は2）
- 利用可能な全論理CPUを圧縮ワーカーに使用
- 指定した保存先へ `.tar.zst` を直接書き込み
- tar生成とZstandard圧縮をオンザフライで実行
- 指定ディレクトリ本体をアーカイブの最上位に格納
- Zstandardフレームチェックサムを付与
- 1 MiB以上のファイルは再利用可能な8 MiB入力バッファで高速に読み込み
- 1 MiB未満のファイルは小ファイル向けの軽量な読み込み経路を維持
- Ctrl+Cおよび通常エラー時に途中ファイルを削除
- NTFSのACLおよび代替データストリームは保存対象外

## 使用方法

```powershell
fast-tarzst.exe "C:\圧縮元" "D:\保存先"
```

圧縮レベルを指定する場合：

```powershell
fast-tarzst.exe --level 10 "C:\圧縮元" "D:\保存先"
```

出力名は次の形式で自動生成されます。

```text
圧縮元名_YYYYMMDD-HHMMSS.tar.zst
```

同じ秒に同名ファイルが存在する場合は `_1`、`_2` のような連番を追加し、既存ファイルを上書きしません。

保存先が圧縮元と同じ場所、または圧縮元の配下にある場合は、作成中のアーカイブを取り込まないよう処理を拒否します。

## Linuxでの展開

GNU tarが使用する `zstd` コマンドを導入したうえで展開します。

```bash
sudo apt-get install zstd
tar --zstd -xf 圧縮元名_YYYYMMDD-HHMMSS.tar.zst
```

## ビルド

```powershell
cargo build --release
```

生成物は `target\release\fast-tarzst.exe` です。実行時にRustや外部の `tar.exe`、`zstd.exe`は必要ありません。

tar生成には同梱した`tar` crate 0.4.46を使用します。NVMeからZstandardワーカーへ十分な速度でデータを供給するため、1 MiB以上のエントリだけ、ローカルパッチによるスレッド単位の再利用可能な8 MiBバッファを使用します。アーカイブ形式や展開互換性は通常のtar.zstと同じです。

## 注意事項

- 処理中に圧縮元のファイルが変更された場合、アーカイブ全体の一貫性は保証されません。
- 電源断やプロセスの強制終了では、途中まで書かれた `.tar.zst` が残る場合があります。
- シンボリックリンクおよびジャンクションは追跡せず、リンクとして格納します。
