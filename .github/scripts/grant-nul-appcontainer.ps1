# CI-ONLY FIXTURE. Never part of the product, never run on a user's machine.
#
# Why: on Windows Server 2022 and 2025 (the GitHub windows-2022 and
# windows-latest images) the DACL of the NUL device (\Device\Null) has no
# entry for ALL APPLICATION PACKAGES (S-1-15-2-1) or ALL RESTRICTED
# APPLICATION PACKAGES (S-1-15-2-2). An AppContainer process therefore cannot
# open NUL, and git (which opens /dev/null, i.e. NUL, at start) dies with
# "could not open '/dev/null' for reading and writing: Permission denied".
# Windows 11 24H2 grants both SIDs 0x1201bf (generic read + write, no
# WRITE_DAC/WRITE_OWNER/DELETE) by default; this script gives the runner that
# same 24H2-class DACL so the AppContainer tests run as on a user's 24H2 PC.
#
# The grant is job-wide (the device DACL is global until reboot), so every
# Windows result from this job is evidence for a 24H2-class NUL DACL, not for
# stock Windows Server. The product's own probe/opt-in setup is issue #111.
#
# Behaviour: read the current DACL, keep every existing ACE, append an allow
# ACE (mask 0x1201bf) for each of the two SIDs that lacks one, write it back,
# re-read and verify. Prints the SDDL before and after. Fails (exit 1) if the
# DACL cannot be read, is NULL, or cannot be written; never replaces it with
# a NULL or empty DACL.
#
# Writes HARNESS_CI_NUL_GRANT=<what was done> to $GITHUB_ENV for the evidence
# script.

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

    // Owner + DACL of a device (\\.\NUL by default) as a self-relative security descriptor.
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

    public static void WriteDacl(byte[] dacl, bool isProtected) {
        using (SafeFileHandle h = Open(@"\\.\NUL", READ_CONTROL | WRITE_DAC)) {
            uint info = DACL_SECURITY_INFORMATION |
                (isProtected ? PROTECTED_DACL_SECURITY_INFORMATION : UNPROTECTED_DACL_SECURITY_INFORMATION);
            uint rc = SetSecurityInfo(h, SE_KERNEL_OBJECT, info, IntPtr.Zero, IntPtr.Zero, dacl, IntPtr.Zero);
            if (rc != 0) throw Fail("SetSecurityInfo(NUL)", (int)rc);
        }
    }
}
'@

$Mask = 0x1201bf
$Sids = @(
    [System.Security.Principal.SecurityIdentifier]'S-1-15-2-1', # ALL APPLICATION PACKAGES
    [System.Security.Principal.SecurityIdentifier]'S-1-15-2-2'  # ALL RESTRICTED APPLICATION PACKAGES
)
$All = [System.Security.AccessControl.AccessControlSections]::All

function Read-NulSd {
    New-Object System.Security.AccessControl.RawSecurityDescriptor -ArgumentList ([HarnessCiNulDacl]::Read()), 0
}

function Test-NulAllow($acl, $sid) {
    foreach ($ace in $acl) {
        if (-not ($ace -is [System.Security.AccessControl.CommonAce])) { continue }
        $allow = [int]$ace.AceQualifier -eq [int][System.Security.AccessControl.AceQualifier]::AccessAllowed
        $same = $ace.SecurityIdentifier.Value -eq $sid.Value
        $full = ([int]$ace.AccessMask -band $Mask) -eq $Mask
        $inheritOnly = ([int]$ace.AceFlags -band [int][System.Security.AccessControl.AceFlags]::InheritOnly) -ne 0
        if ($allow -and $same -and $full -and -not $inheritOnly) {
            return $true
        }
    }
    return $false
}

$before = Read-NulSd
$original = Read-NulSd  # untouched copy for the "nothing removed" check
"NUL SDDL before: $($before.GetSddlForm($All))"
$acl = $before.DiscretionaryAcl
if ($null -eq $acl) {
    throw 'NUL has a NULL DACL; refusing to touch it (unexpected on a GitHub runner).'
}
if ($acl.Count -eq 0) {
    throw 'NUL has an empty DACL; refusing to touch it (unexpected on a GitHub runner).'
}

$added = @()
foreach ($sid in $Sids) {
    if (Test-NulAllow $acl $sid) {
        "already allowed: $sid"
        continue
    }
    $ace = New-Object System.Security.AccessControl.CommonAce -ArgumentList `
        ([System.Security.AccessControl.AceFlags]::None),
        ([System.Security.AccessControl.AceQualifier]::AccessAllowed),
        $Mask, $sid, $false, $null
    # Appended after the existing ACEs: existing deny ACEs keep precedence.
    $acl.InsertAce($acl.Count, $ace)
    $added += $sid.Value
}

if ($added.Count -gt 0) {
    $bytes = New-Object byte[] $acl.BinaryLength
    $acl.GetBinaryForm($bytes, 0)
    $protected = [bool]($before.ControlFlags -band [System.Security.AccessControl.ControlFlags]::DiscretionaryAclProtected)
    [HarnessCiNulDacl]::WriteDacl($bytes, $protected)
}

$after = Read-NulSd
"NUL SDDL after:  $($after.GetSddlForm($All))"
foreach ($sid in $Sids) {
    if (-not (Test-NulAllow $after.DiscretionaryAcl $sid)) {
        throw "NUL DACL still has no allow ACE 0x1201bf for $sid after the write"
    }
}
# Every ACE that was there before is still there, byte for byte.
function Get-AceKeys($rawAcl) {
    foreach ($ace in $rawAcl) {
        $b = New-Object byte[] $ace.BinaryLength
        $ace.GetBinaryForm($b, 0)
        [BitConverter]::ToString($b)
    }
}
$afterKeys = @(Get-AceKeys $after.DiscretionaryAcl)
foreach ($key in @(Get-AceKeys $original.DiscretionaryAcl)) {
    if ($afterKeys -notcontains $key) {
        throw "an ACE present before the write is missing after it: $key"
    }
}

if ($added.Count -gt 0) {
    $state = "added allow 0x1201bf for $($added -join ',') (24H2-class NUL DACL)"
} else {
    $state = 'none needed: NUL already allowed S-1-15-2-1 and S-1-15-2-2 (24H2-class NUL DACL)'
}
"NUL grant: $state"
if ($env:GITHUB_ENV) {
    # UTF-8 without BOM.
    [System.IO.File]::AppendAllText($env:GITHUB_ENV, "HARNESS_CI_NUL_GRANT=$state`n")
}

# Read only, for the evidence (issue #111): git also needs the mount point
# manager inside the AppContainer to find its working directory
# (GetFinalPathNameByHandleW with VOLUME_NAME_DOS). Windows 11 24H2 allows
# AppContainers FX on it; this prints the runner's DACL. Nothing is changed.
try {
    $mpm = New-Object System.Security.AccessControl.RawSecurityDescriptor -ArgumentList ([HarnessCiNulDacl]::Read('\\.\MountPointManager')), 0
    "MountPointManager SDDL (read only, not changed): $($mpm.GetSddlForm($All))"
} catch {
    "MountPointManager SDDL could not be read: $($_.Exception.Message)"
}
