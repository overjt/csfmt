using System.Runtime.InteropServices;
public unsafe class C {
    [DllImport("A")]
    private static extern delegate* unmanaged<void> GetFunc();

    private delegate* unmanaged<void> s_func;

    public delegate* unmanaged<void> M() {
        delegate* unmanaged<void> func = s_func;
        if (func == null)
        {
            func = s_func = GetFunc();
        }
        return func;
    }
}