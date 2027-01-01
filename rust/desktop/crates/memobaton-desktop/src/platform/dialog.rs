//! Native system prompts. Only static source is executed. All labels and passages
//! are data, and pairing links travel on the child stdout pipe only.
use tokio::process::Command;

#[cfg(target_os = "macos")]
fn command(message: &str, options: &[&str], mode: &str) -> Command {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args(["-e",r#"
on run argv
    set promptText to item 1 of argv
    set modeName to item 2 of argv
    if modeName is "pair" then
        return text returned of (display dialog promptText default answer "" with hidden answer with title "续记 · MemoBaton" buttons {"取消", "连接"} default button 2 cancel button 1)
    end if
    set labels to items 3 thru -1 of argv
    if modeName is "confirm" then
        return button returned of (display dialog promptText with title "续记 · MemoBaton" buttons labels default button 1 cancel button 1)
    end if
    if modeName is "list" then
        set choice to choose from list labels with title "续记 · MemoBaton" with prompt promptText
        if choice is false then return ""
        return item 1 of choice
    end if
    return button returned of (display dialog promptText with title "续记 · MemoBaton" buttons labels)
end run"#,message,mode]).args(options);
    cmd
}

#[cfg(target_os = "windows")]
fn command(message: &str, options: &[&str], mode: &str) -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut cmd = Command::new(
        std::path::PathBuf::from(root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    );
    cmd.creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-STA",
            "-Command",
            r#"
$ErrorActionPreference='Stop'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
Add-Type -AssemblyName System.Windows.Forms
$form=New-Object Windows.Forms.Form
$form.Text='续记 · MemoBaton'
$form.Width=490
$form.Height=320
$form.StartPosition='CenterScreen'
$form.Topmost=$true
$label=New-Object Windows.Forms.Label
$label.SetBounds(22,22,434,145)
$label.Text=$env:MB_PROMPT
$label.UseMnemonic=$false
$form.Controls.Add($label)
$opts=@(ConvertFrom-Json $env:MB_OPTIONS)
if ($env:MB_KIND -eq 'pair'){
  $field=New-Object Windows.Forms.TextBox
  $field.UseSystemPasswordChar=$true
} elseif ($env:MB_KIND -eq 'list'){
  $field=New-Object Windows.Forms.ComboBox
  $field.DropDownStyle='DropDownList'
  $field.Items.AddRange($opts)
  $field.SelectedIndex=0
}
if ($field){
  $field.SetBounds(22,170,430,32)
  $form.Controls.Add($field)
  $opts=@('确定')
}
$x=450
for ($i=$opts.Count-1;$i -ge 0;$i--){
  $button=New-Object Windows.Forms.Button
  $button.Text=$opts[$i]
  if ($env:MB_KIND -eq 'confirm'){
    $button.TabIndex=$i
    if ($i -eq 0){$form.CancelButton=$button; $form.AcceptButton=$button}
  }
  $x-=142
  $button.SetBounds($x,220,135,34)
  $button.Add_Click({$form.Tag=$this.Text; $form.Close()})
  $form.Controls.Add($button)
}
[void]$form.ShowDialog()
if ($form.Tag){if ($field){$field.Text}else{$form.Tag}}
"#,
        ])
        .env("MB_PROMPT", message)
        .env("MB_KIND", mode)
        .env("MB_OPTIONS", serde_json::to_string(options).unwrap());
    cmd
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn command(_: &str, _: &[&str], _: &str) -> Command {
    Command::new("false")
}

pub async fn ask(message: &str, options: &[&str], mode: &str) -> String {
    command(message, options, mode)
        .kill_on_drop(true)
        .output()
        .await
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

pub async fn tell(message: &str) {
    ask(message, &["知道了"], "buttons").await;
}
