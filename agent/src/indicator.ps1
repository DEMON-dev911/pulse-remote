# Windows tray icon shown while a remote session is active. Prints "disconnect" when asked to.
Add-Type -AssemblyName System.Windows.Forms, System.Drawing
$icon = New-Object System.Windows.Forms.NotifyIcon
$icon.Icon = [System.Drawing.SystemIcons]::Warning
$icon.Text = $env:PULSE_LABEL
$menu = New-Object System.Windows.Forms.ContextMenuStrip
$item = $menu.Items.Add("Disconnect")
$item.add_Click({
    [Console]::Out.WriteLine("disconnect")
    [Console]::Out.Flush()
    $icon.Visible = $false
    [System.Windows.Forms.Application]::Exit()
})
$icon.ContextMenuStrip = $menu
$icon.Visible = $true
$icon.ShowBalloonTip(5000, "Pulse Remote", $env:PULSE_LABEL, "Warning")
[System.Windows.Forms.Application]::Run()
