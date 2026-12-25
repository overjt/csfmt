#define test
class Program
{
    static void Main()
    {
        if (true)
        {
            return;
        }
#if test
#endif
    }
}