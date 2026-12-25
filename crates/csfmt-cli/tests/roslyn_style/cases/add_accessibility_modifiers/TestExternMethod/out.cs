using System;
using System.Runtime.InteropServices;

internal class Program
{
    [DllImport("User32.dll", CharSet = CharSet.Unicode)]
    private static extern int MessageBox(IntPtr h, string m, string c, int type);
}