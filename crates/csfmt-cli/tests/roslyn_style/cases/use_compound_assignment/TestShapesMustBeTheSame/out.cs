class Program
{
    private static string s_goo;
    private static string s_goo2;
    private static string Goo => s_goo ?? (s_goo2 = new string('c', 42));
}