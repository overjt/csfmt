class Program
{
    private static string s_goo;
    private static string Goo => s_goo ?? (s_goo ??= new string('c', 42));
}