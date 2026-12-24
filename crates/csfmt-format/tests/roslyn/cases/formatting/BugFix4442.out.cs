class Program
{
    static void Main(string[] args)
    {
        string str = "ab,die|wo";
        string[] a = str.Split(new char[] { ',', '|' })
            ;
    }
}