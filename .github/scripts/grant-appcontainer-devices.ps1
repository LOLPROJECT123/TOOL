# CI-ONLY FIXTURE. Never part of the product, never run on a user's machine.
#
# Why: on Windows Server 2022 and 2025 (the GitHub windows-2022 and
# windows-latest images) two device DACLs have no entry for ALL APPLICATION
# PACKAGES (S-1-15-2-1) or ALL RESTRICTED APPLICATION PACKAGES (S-1-15-2-2),
# which both have on the one Windows 11 computer tested:
#   * NUL (\Device\Null): Windows 11 allows both SIDs 0x1201bf (generic read
#     + write, no WRITE_DAC/WRITE_OWNER/DELETE). Without it git, which opens
#     /dev/null at start, dies in the AppContainer with "could not open
#     '/dev/null' for reading and writing: Permission denied".
#   * The mount point manager (\\.\MountPointManager): Windows 11 allows both
#     SIDs 0x1200a0 (FILE_GENERIC_EXECUTE). Without it
#     GetFinalPathNameByHandleW(VOLUME_NAME_DOS) is denied, so git cannot find
#     its working directory ("Unable to read current working directory:
#     Permission denied").
# This script gives the runner those Windows 11-class DACLs, so the
# AppContainer tests run as on a user's Windows 11 PC. Nothing else is granted.
#
# The grants are job-wide (device DACLs are global until reboot), so every
# Windows result from this job is evidence for Windows 11-class NUL and mount
# point manager DACLs, not for stock Windows Server. The product's own device
# check is in gateway/src/sandbox/device_probe.rs (issue #111).
#
# Behaviour, per device: read the current DACL, keep every existing ACE and
# the protected flag, append an allow ACE for each of the two SIDs that lacks
# one, write it back, re-read and verify. Prints the SDDL before and after.
# Fails (exit 1) if a DACL cannot be read, is NULL or empty, or cannot be
# written; never replaces it with a NULL or empty DACL.
#
# Writes HARNESS_CI_DEVICE_GRANT=<what was done> to $GITHUB_ENV for the
# evidence script.

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

public static class HarnessCiNulDacl {
    public const uint READ_CONTROL = 0x00020000;
    public const uint WRITE_DAC = 0x00040000;
    public const uint FILE_SHARE_READ_WRITE = 0x3;
    public const uint OPEN_EXISTING = 3;
    public const int SE_KERNEL_OBJECT = 6;
    public const uint OWNER_SECURITY_INFORMATION = 0x1;
    public const uint DACL_SECURITY_INFORMATION = 0x4;
    public const uint PROTECTED_DACL_SECURITY_INFORMATION = 0x80000000;
    public const uint UNPROTECTED_DACL_SECURITY_INFORMATION = 0x20000000;

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern SafeFileHandle CreateFileW(string name, uint access, uint share, IntPtr sa,
        uint disposition, uint flags, IntPtr template);

    [DllImport("advapi32.dll")]
    public static extern uint GetSecurityInfo(SafeFileHandle handle, int objectType, uint info,
        IntPtr owner, IntPtr group, IntPtr dacl, IntPtr sacl, out IntPtr sd);

    [DllImport("advapi32.dll")]
    public static extern uint SetSecurityInfo(SafeFileHandle handle, int objectType, uint info,
        IntPtr owner, IntPtr group, byte[] dacl, IntPtr sacl);

    [DllImport("advapi32.dll")]
    public static extern uint GetSecurityDescriptorLength(IntPtr sd);

    [DllImport("kernel32.dll")]
    public static extern IntPtr LocalFree(IntPtr p);

    static Exception Fail(string what, int code) {
        return new Exception(what + " failed: " + new System.ComponentModel.Win32Exception(code).Message + " (error " + code + ")");
    }

    public static SafeFileHandle Open(string path, uint access) {
        SafeFileHandle h = CreateFileW(path, access, FILE_SHARE_READ_WRITE, IntPtr.Zero, OPEN_EXISTING, 0, IntPtr.Zero);
        if (h.IsInvalid) {
            throw Fail("CreateFile(" + path + ")", Marshal.GetLastWin32Error());
        }
        return h;
    }

    // Owner + DACL of a device as a self-relative security descriptor.
    public static byte[] Read() { return Read(@"\\.\NUL"); }

    public static byte[] Read(string path) {
        using (SafeFileHandle h = Open(path, READ_CONTROL)) {
            IntPtr sd;
            uint rc = GetSecurityInfo(h, SE_KERNEL_OBJECT, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, IntPtr.Zero, out sd);
            if (rc != 0) throw Fail("GetSecurityInfo(" + path + ")", (int)rc);
            try {
                int len = (int)GetSecurityDescriptorLength(sd);
                byte[] buf = new byte[len];
                Marshal.Copy(sd, buf, 0, len);
                return buf;
            } finally {
                LocalFree(sd);
            }
        }
    }

    public static void WriteDacl(string path, byte[] dacl, bool isProtected) {
        using (SafeFileHandle h = Open(path, READ_CONTROL | WRITE_DAC)) {
            uint info = DACL_SECURITY_INFORMATION |
                (isProtected ? PROTECTED_DACL_SECURITY_INFORMATION : UNPROTECTED_DACL_SECURITY_INFORMATION);
            uint rc = SetSecurityInfo(h, SE_KERNEL_OBJECT, info, IntPtr.Zero, IntPtr.Zero, dacl, IntPtr.Zero);
            if (rc != 0) throw Fail("SetSecurityInfo(" + path + ")", (int)rc);
        }
    }
}
'@

$Sids = @(
    [System.Security.Principal.SecurityIdentifier]'S-1-15-2-1', # ALL APPLICATION PACKAGES
    [System.Security.Principal.SecurityIdentifier]'S-1-15-2-2'  # ALL RESTRICTED APPLICATION PACKAGES
)
$All = [System.Security.AccessControl.AccessControlSections]::All

function Read-DeviceSd($path) {
    New-Object System.Security.AccessControl.RawSecurityDescriptor -ArgumentList ([HarnessCiNulDacl]::Read($path)), 0
}

# True if $acl has an allow ACE for $sid covering every bit of $mask.
function Test-DeviceAllow($acl, $sid, $mask) {
    foreach ($ace in $acl) {
        if (-not ($ace -is [System.Security.AccessControl.CommonAce])) { continue }
        $allow = [int]$ace.AceQualifier -eq [int][System.Security.AccessControl.AceQualifier]::AccessAllowed
        $same = $ace.SecurityIdentifier.Value -eq $sid.Value
        $full = ([int]$ace.AccessMask -band $mask) -eq $mask
        $inheritOnly = ([int]$ace.AceFlags -band [int][System.Security.AccessControl.AceFlags]::InheritOnly) -ne 0
        if ($allow -and $same -and $full -and -not $inheritOnly) {
            return $true
        }
    }
    return $false
}

function Get-AceKeys($rawAcl) {
    foreach ($ace in $rawAcl) {
        $b = New-Object byte[] $ace.BinaryLength
        $ace.GetBinaryForm($b, 0)
        [BitConverter]::ToString($b)
    }
}

# Merge-only grant on one device. Returns a one-line description.
function Grant-Device([string]$name, [string]$path, [int]$mask) {
    $hex = '0x{0:x}' -f $mask
    $before = Read-DeviceSd $path
    $original = Read-DeviceSd $path  # untouched copy for the "nothing removed" check
    Write-Host "$name SDDL before: $($before.GetSddlForm($All))"
    $acl = $before.DiscretionaryAcl
    if ($null -eq $acl) { throw "$name has a NULL DACL; refusing to touch it (unexpected on a GitHub runner)." }
    if ($acl.Count -eq 0) { throw "$name has an empty DACL; refusing to touch it (unexpected on a GitHub runner)." }

    $added = @()
    foreach ($sid in $Sids) {
        if (Test-DeviceAllow $acl $sid $mask) {
            Write-Host "$name already allows $hex for $sid"
            continue
        }
        $ace = New-Object System.Security.AccessControl.CommonAce -ArgumentList `
            ([System.Security.AccessControl.AceFlags]::None),
            ([System.Security.AccessControl.AceQualifier]::AccessAllowed),
            $mask, $sid, $false, $null
        # Appended after the existing ACEs: existing deny ACEs keep precedence.
        $acl.InsertAce($acl.Count, $ace)
        $added += $sid.Value
    }

    if ($added.Count -gt 0) {
        $bytes = New-Object byte[] $acl.BinaryLength
        $acl.GetBinaryForm($bytes, 0)
        $protected = [bool]($before.ControlFlags -band [System.Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
        [HarnessCiNulDacl]::WriteDacl($path, $bytes, $protected)
    }

    $after = Read-DeviceSd $path
    Write-Host "$name SDDL after:  $($after.GetSddlForm($All))"
    foreach ($sid in $Sids) {
        if (-not (Test-DeviceAllow $after.DiscretionaryAcl $sid $mask)) {
            throw "$name DACL still has no allow ACE $hex for $sid after the write"
        }
    }
    $afterKeys = @(Get-AceKeys $after.DiscretionaryAcl)
    foreach ($key in @(Get-AceKeys $original.DiscretionaryAcl)) {
        if ($afterKeys -notcontains $key) { throw "$name`: an ACE present before the write is missing after it: $key" }
    }
    $wasProtected = [bool]($original.ControlFlags -band [System.Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
    $isProtected = [bool]($after.ControlFlags -band [System.Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
    if ($wasProtected -ne $isProtected) { throw "$name`: DACL protected flag changed ($wasProtected -> $isProtected)" }

    if ($added.Count -gt 0) {
        return "$name added allow $hex for $($added -join ',')"
    }
    return "$name already allowed $hex for S-1-15-2-1,S-1-15-2-2"
}

# NUL: generic read + write (0x1201bf). Mount point manager: FILE_GENERIC_EXECUTE
# (0x1200a0), what Windows 11 gives AppContainers on it; enough for
# GetFinalPathNameByHandleW to ask it for a drive letter.
$results = @(
    (Grant-Device 'NUL' '\\.\NUL' 0x1201bf),
    (Grant-Device 'MountPointManager' '\\.\MountPointManager' 0x1200a0)
)
$state = ($results -join '; ') + ' (Windows 11-class device DACLs)'
"device grants: $state"
if ($env:GITHUB_ENV) {
    # UTF-8 without BOM.
    [System.IO.File]::AppendAllText($env:GITHUB_ENV, "HARNESS_CI_DEVICE_GRANT=$state`n")
}
